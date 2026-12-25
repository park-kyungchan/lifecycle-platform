#!/usr/bin/env bash
# Test of scripts/ap-archive (specs/ap/archive.md) with fakes of `rclone`, `gpg`, `gpgconf` and `ont` on PATH and the
# real `zstd` (a fake of it on a check host that has none), every path under one temporary directory but the GnuPG homes of the runs under /dev/shm (R21): the
# forms that answer `usage`, the selection of whole old sessions in a scratch tree, plan, the upload as ciphertext,
# its verification against the fake remote, check-restore to `restorable` with every SHA-256 equal, each refusal and
# each failed step, the lock, a run killed during the upload and the abandonment that follows; then restore (every
# SHA-256 compared, unsafe members), prune (the owner word, a session whole or not at all, changed and open files under a
# scratch /proc) and close, each on its own scratch tree and state. No network, no real remote, no host record or store.
# Run by ./check.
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
  case "$1" in --homedir) home=$2; shift ;; --recipient-file) rf=$2; shift ;; --encrypt) mode=enc ;; --decrypt) mode=dec ;; --import) mode=imp; key=$2; shift ;; --version) mode=ver ;; esac
  shift
done
if [ "$mode" = ver ]; then echo "gpg (GnuPG) 2.4.4-fake"; exit 0; fi
[ -d "$home" ] && [ "$(stat -c %a "$home")" = 700 ] && [[ "$home" == /dev/shm/* ]] || { echo "fake gpg: bad home $home" >> "$FAKE_LOG"; exit 9; }
echo "home $home" >> "$FAKE_LOG"
case "$mode" in
  enc)
    [ -f "$rf" ] || exit 9
    case "${GPG_MODE:-}" in fail) cat > /dev/null; exit 1 ;; plain) cat; exit 0 ;; esac
    # The first byte 0x85 is that of an OpenPGP packet; the rest of the header is never read by the tool.
    printf '\205\000\014\003\063\017\014\353\256\344\147\126\001\000\000\322\340\001FAKEPGP %s\n' "$(sha256sum < "$rf" | cut -d' ' -f1)"; tr '\000-\377' '\200-\377\000-\177'
    [ "${GPG_MODE:-}" != late ] || exit 1 ;;
  imp) cp -- "$key" "$home/imported" ;;
  dec)
    python3 -I -c '
import sys
want = open(sys.argv[1], "rb").read().decode().strip().removeprefix("KEY ") if sys.argv[1] else ""
data = sys.stdin.buffer.read()
marker_pos = data.find(b"FAKEPGP ")
if marker_pos < 0: sys.exit(2)
nl = data.find(b"\n", marker_pos)
if nl < 0: sys.exit(2)
hdr = data[marker_pos:nl]
if hdr != (f"FAKEPGP {want}").encode(): sys.exit(2)
rot = bytes((b + 128) % 256 for b in range(256))
sys.stdout.buffer.write(data[nl+1:].translate(rot))
' "$home/imported" || exit 2 ;;
  *) exit 9 ;;
esac
FAKE
printf '#!/usr/bin/env bash\necho "gpgconf $*" >> "$FAKE_LOG"\n' > "$fake/gpgconf"
# fake ont: the owner words are $FAKE_DIR/words.json (rows key, status, act_class, target), the applied requests
# $FAKE_DIR/applied.json. Each call is logged `ont <args>` and `ont-env ONT_ROLE=<value|unset>`, its request in
# ont-bodies.log; it prints a secret on standard error. search: FAKE_PAGE rows a page (default 2) with a continuation,
# FAKE_DUP_KEY=<key> that word twice. get: `unavailable` for a key it does not hold. action validate|apply --client <c>
# of use_owner_word: the criteria of the schema (role lead, word granted, act class, target); FAKE_VALIDATE_FAIL=<code>
# fails that criterion, FAKE_VALIDATE_REFUSE=<code> refuses the validate with that code; apply: `already_applied` for a
# (client, agent, request id) it applied, else the word becomes used; FAKE_APPLY=refuse (submission_criteria),
# kill-before (kills its parent before it applies), kill-after (kills its parent after it applied).
cat > "$fake/ont" <<'FAKE'
#!/usr/bin/env -S python3 -I
import json, os, sys
d, log = os.environ["FAKE_DIR"], os.environ["FAKE_LOG"]
args, env = sys.argv[1:], os.environ.get
with open(log, "a") as f:
    f.write("ont " + " ".join(args) + "\n" + "ont-env ONT_ROLE=" + env("ONT_ROLE", "unset") + "\n")
raw = sys.stdin.read()
with open(os.path.join(d, "ont-bodies.log"), "a") as f:
    f.write(" ".join(args) + " " + raw.strip() + "\n")
print("SECRET_TOKEN", file=sys.stderr)
body = json.loads(raw)
NS = {"instance": "vps://palantirkc", "account": "root"}
wp, ap = os.path.join(d, "words.json"), os.path.join(d, "applied.json")
words = json.load(open(wp)) if os.path.exists(wp) else []
def ident(k):
    return {"object_type": "owner_word", "namespace": NS, "native_key": k}
def fields(w):
    v = lambda x: {"kind": "value", "value": x} if x is not None else {"kind": "absent"}
    return {"status": v(w["status"]), "act_class": v(w["act_class"]), "target": v(w.get("target")), "request": v(None)}
def answer(result):
    print(json.dumps({"status": "ok", "result": result})); sys.exit(0)
def refused(code, **kw):
    print(json.dumps(dict(status="refused", code=code, hint="h", **kw))); sys.exit(2)
if args == ["search"]:
    ot = body.get("object_type")
    if ot in ("intent", "hold"):
        sp = os.path.join(d, "store.json")
        store = json.load(open(sp)) if os.path.exists(sp) else {}
        rows = store.get(ot, [])
        qual = env("FAKE_UNQUALIFIED") != "1"
        answer({"objects": rows, "basis": {"qualified": qual}, "continuation": None})
    rows = words + [w for w in words if w["key"] == env("FAKE_DUP_KEY")]
    page, start = int(env("FAKE_PAGE", "2")), int(body.get("continuation", "c1:0").split(":")[1])
    cont = f"c1:{start + page}" if start + page < len(rows) else None
    answer({"objects": [{"id": ident(w["key"]), "title": w["act_class"], "head": {"revision": "r1", "fields": fields(w)}}
                        for w in rows[start:start + page]], "basis": {"qualified": True}, "continuation": cont})
if args == ["get"]:
    if body.get("id", {}).get("object_type") == "unit":
        sp = os.path.join(d, "store.json")
        store = json.load(open(sp)) if os.path.exists(sp) else {}
        found = [u for u in store.get("unit", []) if u.get("id") == body["id"]]
        if not found:
            refused("unavailable")
        answer({"objects": found})
    found = [w for w in words if body["id"] == ident(w["key"])]
    if not found:
        refused("unavailable")
    answer({"objects": [{"id": body["id"], "head": "r1", "observations": [{"revision": "r1", "fields": fields(found[0])}]}]})
if args[:2] in (["action", "validate"], ["action", "apply"]) and len(args) == 4 and args[2] == "--client":
    apply = args[1] == "apply"
    if apply and env("FAKE_APPLY") == "kill-before":
        os.kill(os.getppid(), 9); sys.exit(1)
    if not apply and env("FAKE_VALIDATE_REFUSE"):
        refused(env("FAKE_VALIDATE_REFUSE"))
    if body.get("action_type") != "use_owner_word":
        refused("unknown_action")
    applied = json.load(open(ap)) if os.path.exists(ap) else {}
    rk = f'{args[3]}|{body.get("agent")}|{body.get("request_id")}'
    if apply and rk in applied:
        answer({"outcome": "already_applied", "action_id": applied[rk], "edits": []})
    p = body["parameters"]
    w = next((w for w in words if p["owner_word"] == ident(w["key"])), None)
    crit = [("not_the_lead", body.get("role") == "lead"),
            ("word_not_granted", w is not None and w["status"] == "granted" and env("FAKE_VALIDATE_FAIL") != "word_not_granted"
             and not (apply and env("FAKE_APPLY") == "refuse")),
            ("word_other_act", w is not None and w["act_class"] == p["act_class"]),
            ("in_store_act", p["act_class"] != "hold_lift"),
            ("word_other_target", w is not None and w.get("target") is not None and w["target"] == p["target"])]
    failed = [c for c, ok in crit if not ok]
    if not apply:
        answer({"valid": not failed, "criteria": [{"code": c, "passed": ok} for c, ok in crit], "basis": [], "edits": []})
    if failed:
        refused("submission_criteria", failed=failed)
    w["status"] = "used"; json.dump(words, open(wp, "w"))
    applied[rk] = f"act-{len(applied)}"; json.dump(applied, open(ap, "w"))
    if env("FAKE_APPLY") == "kill-after":
        os.kill(os.getppid(), 9); sys.exit(1)
    answer({"outcome": "applied", "action_id": applied[rk], "edits": []})
refused("invalid_request")
FAKE
chmod +x "$fake/rclone" "$fake/gpg" "$fake/gpgconf" "$fake/ont"
# fake gcloud: logs its call, prints a secret on standard error, and writes $FAKE_DIR/key.asc to standard output
# unless GCLOUD_FAIL=1 (exit 1) or GCLOUD_EMPTY=1 (empty output).
cat > "$fake/gcloud" <<'FAKE'
#!/usr/bin/env bash
echo "gcloud $*" >> "$FAKE_LOG"; echo SECRET_TOKEN >&2
[ -z "${GCLOUD_FAIL:-}" ] || exit 1
[ -z "${GCLOUD_EMPTY:-}" ] || exit 0
cat -- "${GCLOUD_KEY:-$FAKE_DIR/key.asc}"
FAKE
chmod +x "$fake/gcloud"
# zstd: the real one when the host has it; else (or with TEST_FAKE_ZSTD=1) a fake that takes `--version` and the two
# compression argument lists of the tool, `-q -c` (a line FAKEZSTD, then its input) and `-d -q -c` (the input without
# that line, else exit 1).
if [ -n "${TEST_FAKE_ZSTD:-}" ] || ! command -v zstd > /dev/null 2>&1; then
  echo "note: no zstd on this host: a fake zstd stands in"
  cat > "$fake/zstd" <<'FAKE'
#!/usr/bin/env bash
export LC_ALL=C
case "$*" in
  "--version") echo "*** zstd command line interface 64-bits v1.5.5-fake ***" ;;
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
old=$(ep 2026-11-01T00:00:00Z); new=$(ep 2026-12-10T00:00:00Z); cutoff=$(ep 2026-12-04T14:00:00Z)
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
# The malformed forms of every verb, and every other list, answer `usage`: exit 2, one line on standard error, none on standard output.
allusage=1
for args in "" "frobnicate" "restore x --key-file $key" "restore x --into $t/i --into $t/i --key-file $key" "restore x --into $t/i" \
  "restore x y --into $t/i --key-file $key" "restore --into $t/i --key-file $key" "restore x --into --key-file $key" \
  "prune x --owner-word k --client c --agent a" "prune x --owner-word k --client c --agent a --session s --session s" \
  "prune --owner-word k --client c --agent a --session s" "prune x --owner-word k --client c --agent a --session s --into d" \
  "prune x --owner-word --client c --agent a --session s" "close x --owner-word k --client c --agent a --session s" \
  "close x --client c --agent a" "close x y --client c --agent a --session s" "close --client c --agent a --session s" \
  "plan" "plan session-records extra" "plan session-records --x y" "plan-rebuildable extra" "plan-rebuildable --x y" "upload" \
  "prune-rebuildable" "prune-rebuildable x --owner-word k --client c --agent a" "prune-rebuildable x --owner-word k --client c --agent a --session s --into d" \
  "prune-rebuildable --owner-word k --client c --agent a --session s" \
  "upload --verify" "upload session-records --verify x" "upload --verify a --verify b" "check-restore x" \
  "check-restore x --key-file" "check-restore x --key-file $key --key-file $key" "check-restore x y --key-file $key" \
  "check-restore x --other v --key-file $key" "check-restore --key-file=$key x" \
  "prove" "prove x y" "prove x --key-file $key" "prove --key-file $key x"; do
  # shellcheck disable=SC2086
  run $args
  { [ "$rc" -eq 2 ] && err_is usage && [ ! -s "$t/out" ]; } || { allusage=0; echo "  usage form: [$args] rc=$rc $(cat "$t/err")"; }
done
AP_ARCHIVE_NOW=yesterday run plan session-records; { [ "$rc" -eq 2 ] && err_is usage; } || allusage=0
# An AP_ARCHIVE_NOW later than the clock: usage, so the variable can only move the cutoff back.
AP_ARCHIVE_NOW=2099-01-01T00:00:00Z run plan session-records; { [ "$rc" -eq 2 ] && err_is usage && [ ! -s "$t/out" ]; } || { allusage=0; echo "  a later AP_ARCHIVE_NOW rc=$rc"; }
{ [ "$allusage" = 1 ] && [ ! -e "$state" ] && [ ! -s "$FAKE_LOG" ]; } && ok "usage: a malformed form of restore, prune or close, an AP_ARCHIVE_NOW later than the clock, and every other list exit 2 with {\"error\":{\"code\":\"usage\"}}, nothing made, no process" || bad "usage"
run check-restore x --key-file "$key"; [ "$rc" -eq 2 ] && err_is unknown_record && ok "the options of a verb come in any order (check-restore <id> --key-file)" || bad "order rc=$rc"
run check-restore --key-file "$key" x; [ "$rc" -eq 2 ] && err_is unknown_record && ok "the options of a verb come in any order (check-restore --key-file <path> <id>)" || bad "order2 rc=$rc"

# spec: specs/ap/archive.md#R5
run plan no-such-class; p1=$rc; e1=$(cat "$t/err"); run upload no-such-class
{ [ "$p1" -eq 2 ] && [ "$e1" = '{"error":{"code":"unknown_class"}}' ] && [ "$rc" -eq 2 ] && err_is unknown_class && [ ! -s "$t/out" ]; } \
  && ok "a class that is not a row of the table: unknown_class (exit 2), by plan as by upload" || bad "unknown_class $p1 $rc"

# spec: specs/ap/archive.md#R7
# spec: specs/ap/archive.md#R8
# spec: specs/ap/archive.md#R9
# spec: specs/ap/archive.md#R10
rm -rf -- "$state"; reset
run plan session-records
plan_want='{"class":"session-records","cutoff":"2026-12-04T14:00:00Z","sessions":3,"files":4,"bytes":'$(( $(stat -c %s "$A/s1.jsonl") + $(stat -c %s "$A/s1/sub/tool.txt") + $(stat -c %s "$A/s2.jsonl") + $(stat -c %s "$B/s7.jsonl") ))',"links_skipped":1}'
{ [ "$rc" -eq 0 ] && [ "$(out)" = "$plan_want" ] && [ ! -s "$t/err" ]; } && ok "plan: three whole old sessions of two roots, four files, one link skipped, the cutoff now minus 7 days" || bad "plan rc=$rc $(out) $(cat "$t/err")"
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
AP_BACKUP_CONFIG=$t/c-noremote.json run prove x; r6=$rc; e6=$(cat "$t/err")
{ [ "$r1$r2$r3$r4$r5$r6" = 222222 ] && [ "$e1" = '{"error":{"code":"recipient_missing"}}' ] && [ "$e2" = "$e1" ] \
  && [ "$e3" = '{"error":{"code":"remote_missing"}}' ] && [ "$e4" = "$e3" ] && [ "$e5" = "$e3" ] && [ "$e6" = "$e3" ] && [ ! -s "$FAKE_LOG" ] \
  && [ "$(state_files)" = "lock " ] && [ "$(stat -c %a "$state")" = 700 ]; } \
  && ok "settings: recipient_missing, remote_missing (exit 2, no process); the state directory is made 0700 and holds the lock alone" || bad "settings $r1$r2$r3$r4$r5$r6 $(state_files)"

# spec: specs/ap/archive.md#R4
holder() { python3 -I -c 'import fcntl, subprocess, sys; f = open(sys.argv[1], "a"); fcntl.flock(f, fcntl.LOCK_EX); sys.exit(subprocess.run(sys.argv[2:]).returncode)' "$state/lock" "$@"; }
holder timeout 60 python3 -I -B "$tool" upload session-records > "$t/out" 2> "$t/err"; rc=$?
{ [ "$rc" -eq 2 ] && err_is busy && [ ! -s "$t/out" ] && [ ! -s "$FAKE_LOG" ] && [ ! -e "$state/log.jsonl" ]; } && ok "busy: another run holds the lock: upload refused busy without waiting, nothing changed" || bad "busy rc=$rc"
holder timeout 60 python3 -I -B "$tool" check-restore x --key-file "$key" > "$t/out" 2> "$t/err"; rc=$?
{ [ "$rc" -eq 2 ] && err_is busy; } && ok "busy: check-restore too" || bad "busy check-restore rc=$rc"
holder timeout 60 python3 -I -B "$tool" prove x > "$t/out" 2> "$t/err"; rc=$?
{ [ "$rc" -eq 2 ] && err_is busy; } && ok "busy: prove too" || bad "busy prove rc=$rc"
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
{ [ "$rc" -eq 0 ] && [ ! -s "$t/err" ] && [[ "$id" =~ ^session-records-older-7d-20261211T140000Z-[0-9a-f]{8}$ ]] && [ "${id##*-}" = "${msha:0:8}" ] \
  && [ "$(js "$rec" 'r["state"]')" = verified ] && [ "$(js "$rec" 'r["sha256"]')" = "$msha" ]; } \
  && ok "upload: exit 0, the id <class>-older-7d-<now>-<8 hex of the manifest>, the record verified, its sha256 that of the manifest" || bad "upload rc=$rc $rec $(cat "$t/err")"
want_manifest=$(python3 -I -c '
import hashlib, json, os, sys
rows = []
for p in sys.argv[1:]:
    st = os.stat(p); data = open(p, "rb").read()
    rows.append({"path": p[1:], "size": len(data), "mtime_ns": st.st_mtime_ns, "st_ino": st.st_ino, "ctime_ns": st.st_ctime_ns, "sha256": hashlib.sha256(data).hexdigest()})
rows.sort(key=lambda r: r["path"])
sys.stdout.write("".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows))' "$A/s1.jsonl" "$A/s1/sub/tool.txt" "$A/s2.jsonl" "$B/s7.jsonl")
[ "$(cat "$t/manifest")" = "$want_manifest" ] && ok "the manifest: one line a file, sorted by path (absolute without its first /), size, mtime_ns, st_ino, ctime_ns, sha256; nothing outside the three sessions" || bad "manifest $(cat "$t/manifest")"
{ [ "$(js "$rec" 'list(r)')" = "['id', 'class', 'cutoff', 'sessions', 'files', 'bytes', 'links_skipped', 'remote', 'remote_id', 'md5', 'remote_bytes', 'sha256', 'recipient_sha256', 'state', 'stable_stream', 'ciphertext_sha256']" ] \
  && [ "$(js "$rec" '(r["class"], r["cutoff"], r["sessions"], r["files"], r["links_skipped"], r["recipient_sha256"])')" = "('session-records', '2026-12-04T14:00:00Z', 3, 4, 1, '$rcp_sha')" ] \
  && [ "$(js "$rec" 'r["bytes"]')" = "$(js "$plan_want" 'r["bytes"]')" ] \
  && [ "$(js "$rec" 'r["remote"]')" = "r:vps-session-records-enc/$id.tar.zst.gpg" ] && [ "$(js "$rec" 'r["remote_id"]')" = "id-$id.tar.zst.gpg" ] \
  && [ "$(js "$rec" 'r["md5"]')" = "$(md5sum < "$remote/$id.tar.zst.gpg" | cut -d' ' -f1)" ] && [ "$(js "$rec" 'r["remote_bytes"]')" = "$(stat -c %s "$remote/$id.tar.zst.gpg")" ]; } \
  && ok "the record: exactly the fields, remote <name>:<directory>/<id>.tar.zst.gpg, remote_id, md5 and byte count of the ciphertext" || bad "record $rec"
states=$(python3 -I -c 'import json, sys; print(" ".join(json.loads(l)["state"] for l in open(sys.argv[1])))' "$state/log.jsonl")
up=$(sed -n 1p "$state/log.jsonl")
{ [ "$states" = "uploading uploaded verified" ] && [ "$(js "$up" '(r["md5"], r["remote_id"], r["remote_bytes"])')" = "('', '', None)" ] \
  && [ "$(js "$up" 'r["sha256"]')" = "$msha" ]; } && ok "the log: uploading (md5 and remote_id empty), uploaded, verified; each line the whole record" || bad "log states: $states"
gl=$(grep '^gpg .* --encrypt ' "$FAKE_LOG" | head -n 1)
{ [ "$(grep -c '^gpg .* --encrypt ' "$FAKE_LOG")" -eq 1 ] && [[ "$gl" == "gpg --homedir /dev/shm/ap-archive."*" --batch --no-tty --quiet --encrypt --recipient-file $rcp" ]] \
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
# Use a fresh state dir so Wave 19A delta exclusion does not omit s1/s2/s7 from `vid`.
saved_state=$state; state=$t/state-hide; mkdir -m 0700 -p "$state"; export AP_ARCHIVE_STATE=$state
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

# Wave 19A R43: re-uploading identical already-verified files against saved_state at same cutoff returns delta_empty.
state=$saved_state; export AP_ARCHIVE_STATE=$state
reset; AP_ARCHIVE_NOW="2026-12-11T14:00:00Z" run upload session-records
{ [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r.get("reason")')" = delta_empty ] && [ "$(calls 'rclone rcat')" -eq 0 ]; } \
  && ok "delta exclusion: identical already-verified files return delta_empty without re-uploading" || bad "delta_empty rc=$rc $(out)"

# A stream that fails: gpg ends 1 with nothing, gpg writes no OpenPGP packet, gpg ends 1 after its output, rclone ends 1.
# Run in a fresh state directory so Wave 19A delta exclusion does not skip the fixture files.
state=$t/state-stream; export AP_ARCHIVE_STATE=$state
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
# F3: fake rclone inherits AP_ARCHIVE_STATE/lock and sleeps 1s after kill -9 $PPID; wait for it to release lock.
sleep 1.3
reset; AP_ARCHIVE_NOW=2026-12-11T14:11:00Z run upload session-records; nid=$(js "$(out)" 'r["id"]')
ab=$(last "$kid")
{ [ "$rc" -eq 0 ] && [ "$(js "$ab" 'r["state"]')" = abandoned ] && [ "$(js "$ab" 'r["remote_object"]')" = "$kid.tar.zst.gpg" ] && [ -f "$remote/$kid.tar.zst.gpg" ] \
  && [ "$(js "$(out)" 'r["state"]')" = verified ] && [ "$nid" != "$kid" ]; } \
  && ok "the next upload: the killed record abandoned with remote_object, the object left on the remote, a new archive verified" || bad "abandon rc=$rc $ab"
run check-restore "$nid" --key-file "$key"; [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["state"]')" = restorable ] && ok "the new archive reads back restorable" || bad "nid check-restore rc=$rc"
# spec: specs/ap/archive.md#R38
# An id already used is never written again: the same now and the same selection fail before any write.
# Move the verified record's id to uploading/abandoned check? In fresh state-reuse, seed identical id directly.
state_reuse=$t/state-reuse; mkdir -m 0700 -p "$state_reuse"; export AP_ARCHIVE_STATE=$state_reuse
python3 -I -c 'import json, sys; r = json.loads(open(sys.argv[1]).read().splitlines()[-1]); r["state"] = "abandoned"; open(sys.argv[2], "w").write(json.dumps(r) + "\n")' "$state/log.jsonl" "$state_reuse/log.jsonl"
lines_before=$(wc -l < "$state_reuse/log.jsonl"); reset; AP_ARCHIVE_NOW=2026-12-11T14:11:00Z run upload session-records
{ [ "$rc" -eq 3 ] && err_is stream_failed && [ "$(calls 'rclone rcat')" -eq 0 ] && [ "$(( $(wc -l < "$state_reuse/log.jsonl") - lines_before ))" -eq 0 ]; } && ok "an id the log already holds: the upload fails before it writes, the remote object is not overwritten" || bad "reuse rc=$rc"

# ---- restore, prune and close: their own scratch trees and state directory, so the tree and state above stay as the
# invariants below read them. The open-file test reads AP_ARCHIVE_PROC, a scratch tree of <pid>/fd/<n> links.
state=$t/state2; export AP_ARCHIVE_STATE=$state ONT_ROLE=watch ONT_AGENT=env-agent
mkdir -p "$t/proc-none"; export AP_ARCHIVE_PROC=$t/proc-none
: > "$t/words.json"; echo '[]' > "$t/words.json"
minute=0
# A record of its own tree, ended restorable: the tree $t/p/<name> (its project directory in $P), the id in $rid.
record() {
  local name=$1; shift
  minute=$((minute+1)); P=$t/p/$name/projects/p; mkdir -p "$P"
  "$@"
  AP_ARCHIVE_ROOTS=$t/p/$name AP_ARCHIVE_NOW=$(printf '2026-12-11T13:%02d:00Z' "$minute") run upload session-records
  rid=$(js "$(out)" 'r["id"]')
  run check-restore "$rid" --key-file "$key"
  [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["state"]')" = restorable ] || bad "record $name: rc=$rc $(cat "$t/err")"
}
word() { python3 -I -c 'import json, sys; p = sys.argv[1]; w = json.load(open(p)); w.append({"key": sys.argv[2], "status": sys.argv[3], "act_class": sys.argv[4], "target": sys.argv[5] or None}); json.dump(w, open(p, "w"))' "$t/words.json" "$@"; }
word_status() { python3 -I -c 'import json, sys; print([w["status"] for w in json.load(open(sys.argv[1])) if w["key"] == sys.argv[2]][0])' "$t/words.json" "$1"; }
pr() { run prune "$rid" --owner-word "$1" --client lead-cli --agent lead-agent --session sess-1; }
snap() { (cd "$1" && find . -exec stat -c '%n %F %s %Y' {} + | sort; find . -type f -exec sha256sum {} + | sort); }
states_of() { python3 -I -c 'import json, sys; print(" ".join(json.loads(l)["state"] for l in open(sys.argv[1]) if json.loads(l)["id"] == sys.argv[2]))' "$state/log.jsonl" "$1"; }
counts() { js "$1" '" ".join(str(r[k]) for k in ("deleted", "kept_changed", "kept_open", "kept_with_session", "already_absent", "bytes_freed"))'; }
two_files() { mk "$P/s1.jsonl" '{"s":1,"cwd":"/tmp/test-unprotected"}' "$old"; mk "$P/s1/sub/a.txt" 'a of s1' "$old"; mk "$P/s2.jsonl" '{"s":2,"cwd":"/tmp/test-unprotected"}' "$old"; }

# spec: specs/ap/archive.md#R25
test_prune_refuses_a_record_that_is_not_restorable() {
  minute=$((minute+1)); P=$t/p/verified/projects/p; mkdir -p "$P"; two_files
  AP_ARCHIVE_ROOTS=$t/p/verified AP_ARCHIVE_NOW=$(printf '2026-12-11T13:%02d:00Z' "$minute") run upload session-records
  rid=$(js "$(out)" 'r["id"]'); word w-verified granted deletion "ap-archive:session-records:$rid"
  snap "$t/p/verified" > "$t/snap.before"; lines_before=$(lines); reset
  pr w-verified; r1=$rc; e1=$(cat "$t/err"); o1=$(out)
  run prune no-such-id --owner-word w-verified --client lead-cli --agent lead-agent --session sess-1
  { [ "$r1" -eq 2 ] && [ "$e1" = '{"error":{"code":"record_not_restorable"}}' ] && [ -z "$o1" ] && [ "$rc" -eq 2 ] && err_is unknown_record \
    && [ "$(lines)" = "$lines_before" ] && [ "$(calls 'ont ')" -eq 0 ] && snap "$t/p/verified" | cmp -s - "$t/snap.before"; } \
    && ok "prune of a verified record: record_not_restorable; of an unknown id: unknown_record; exit 2, no store call, nothing deleted" || bad "not restorable $r1 $rc $e1"
}

# spec: specs/ap/archive.md#R25
# spec: specs/ap/archive.md#R36
test_prune_refuses_a_word_of_another_target() {
  record target two_files
  local tgt="ap-archive:session-records:$rid"
  word w-pad-1 granted deletion x; word w-pad-2 used deletion y; word w-pad-3 granted key_custody z
  word w-other granted deletion "ap-archive:session-records:session-records-older-14d-20261211T130000Z-00000000"
  word w-notarget granted deletion ""; word w-used used deletion "$tgt"; word w-act granted key_custody "$tgt"; word w-dup granted deletion "$tgt"
  snap "$t/p/target" > "$t/snap.before"; lines_before=$(lines); local got="" w
  for w in w-other w-notarget w-used w-act w-none; do reset; pr "$w"; got="$got $rc:$(sed -n 's/.*"code":"\([a-z_]*\)".*/\1/p' "$t/err")"; [ -s "$t/out" ] && got="$got+out"; done
  reset; FAKE_DUP_KEY=w-dup pr w-dup; got="$got $rc:$(sed -n 's/.*"code":"\([a-z_]*\)".*/\1/p' "$t/err")"
  { [ "$got" = " 2:word_other_target 2:word_other_target 2:word_not_granted 2:word_other_act 2:word_missing 2:word_missing" ] \
    && [ "$(lines)" = "$lines_before" ] && snap "$t/p/target" | cmp -s - "$t/snap.before" && [ "$(word_status w-other)" = granted ] \
    && ! grep -q '^ont action' "$t/calls-all.log" "$FAKE_LOG"; } \
    && ok "prune refuses a word of another target or none (word_other_target), a used word (word_not_granted), another act (word_other_act), a key none or two words hold (word_missing): exit 2, nothing deleted, nothing validated or applied" || bad "word refusals:$got"
  { [ "$(calls 'ont search')" -ge 2 ] && grep -q '"continuation":"c1:2"' "$t/ont-bodies.log" && ! grep '^search ' "$t/ont-bodies.log" | grep -q 'where\|native_key\|status'; } \
    && ok "the word is found by paging ont search of owner_word (limit 1000, continuation), no filter on its key or status" || bad "search paging"
  { [ "$(js "$(sed -n 's/^search //p' "$t/ont-bodies.log" | head -n 1)" 'r')" = "{'object_type': 'owner_word', 'limit': 1000}" ]; } && ok "the search request: object_type owner_word, limit 1000" || bad "search body"
}

# spec: specs/ap/archive.md#R25
# spec: specs/ap/archive.md#R3
test_prune_refuses_a_word_the_store_would_refuse() {
  record storeword two_files
  word w-store granted deletion "ap-archive:session-records:$rid"
  snap "$t/p/storeword" > "$t/snap.before"; lines_before=$(lines)
  reset; FAKE_VALIDATE_FAIL=word_not_granted pr w-store; r1=$rc; e1=$(cat "$t/err"); v1=$(calls 'ont action validate'); a1=$(calls 'ont action apply')
  reset; FAKE_VALIDATE_REFUSE=role_not_admitted pr w-store; r2=$rc; e2=$(cat "$t/err")
  reset; FAKE_VALIDATE_REFUSE=not_granted pr w-store; r3=$rc; e3=$(cat "$t/err")
  { [ "$r1$r2$r3" = 222 ] && [ "$e1" = '{"error":{"code":"word_not_granted"}}' ] && [ "$e2" = '{"error":{"code":"role_not_admitted"}}' ] \
    && [ "$e3" = '{"error":{"code":"not_granted"}}' ] && [ "$v1" -eq 1 ] && [ "$a1" -eq 0 ] && [ "$(calls 'ont action apply')" -eq 0 ] \
    && [ "$(lines)" = "$lines_before" ] && snap "$t/p/storeword" | cmp -s - "$t/snap.before" && [ "$(word_status w-store)" = granted ]; } \
    && ok "a word ont get shows granted but whose validate fails: its first failed criterion (word_not_granted), a refusal not a criterion with its code (role_not_admitted, not_granted); exit 2, nothing deleted or applied" || bad "store refusal $r1 $e1 / $r2 $e2 / $r3 $e3"
  vb=$(sed -n 's/^action validate --client lead-cli //p' "$t/ont-bodies.log" | tail -n 1)
  [ "$(js "$vb" '(r["action_type"], r["request_id"], r["role"], r["agent"], r["session"], r["parameters"]["act_class"], r["parameters"]["target"], r["parameters"]["owner_word"]["native_key"])')" = "('use_owner_word', '$rid-use-word', 'lead', 'lead-agent', 'sess-1', 'deletion', 'ap-archive:session-records:$rid', 'w-store')" ] \
    && ok "the validate is the request of the apply: use_owner_word, <id>-use-word, role lead, the agent and session given" || bad "validate body $vb"
}

# spec: specs/ap/archive.md#R26
# spec: specs/ap/archive.md#R27
# spec: specs/ap/archive.md#R28
# spec: specs/ap/archive.md#R37
test_prune_keeps_a_changed_file_and_an_open_file() {
  mkone() {
    mk "$P/sa.jsonl" '{"s":"a","cwd":"/tmp/test-unprotected"}' "$old"; mk "$P/sa/sub/f1.txt" 'f1 of sa' "$old"; mk "$P/sa/sub/deeper/f2.txt" 'f2 of sa' "$old"
    mk "$P/sa/subagents/agent-1.jsonl" '{"agent":1,"cwd":"/tmp/test-unprotected"}' "$old"; mk "$P/sa/keep/f3.txt" 'f3 of sa' "$old"
    mk "$P/sb.jsonl" '{"s":"b","cwd":"/tmp/test-unprotected"}' "$old"; mk "$P/sb/g.txt" 'g of sb' "$old"
    mk "$P/sc.jsonl" '{"s":"c","cwd":"/tmp/test-unprotected"}' "$old"
    mk "$P/sd.jsonl" '{"s":"d","cwd":"/tmp/test-unprotected"}' "$old"; mk "$P/sd/x.txt" 'x of sd' "$old"
  }
  record mixed mkone
  word w-mixed granted deletion "ap-archive:session-records:$rid"
  # After the upload: sb's g.txt changes, sc.jsonl is held open, sd's x.txt is gone, a file the manifest does not hold
  # appears in sa/keep, and a link stands beside it.
  mk "$P/sb/g.txt" 'g of sb' "$(ep 2026-11-02T00:00:00Z)"; rm -- "$P/sd/x.txt"; mk "$P/sa/keep/new.txt" 'not in the manifest' "$old"
  ln -s "$P/sb.jsonl" "$P/sa/keep/link"
  mkdir -p "$t/proc-open/4242/fd" "$t/proc-open/self" "$t/proc-open/77/fd"; ln -s "$P/sc.jsonl" "$t/proc-open/4242/fd/3"
  ln -s "$t/no-such-file" "$t/proc-open/77/fd/5"
  freed=$(( $(stat -c %s "$P/sa.jsonl") + $(stat -c %s "$P/sa/sub/f1.txt") + $(stat -c %s "$P/sa/sub/deeper/f2.txt") + $(stat -c %s "$P/sa/subagents/agent-1.jsonl") + $(stat -c %s "$P/sa/keep/f3.txt") + $(stat -c %s "$P/sd.jsonl") ))
  reset; AP_ARCHIVE_PROC=$t/proc-open pr w-mixed; line=$(out)
  { [ "$rc" -eq 0 ] && [ ! -s "$t/err" ] && [ "$(js "$line" 'r["state"]')" = closed ] && [ "$(counts "$line")" = "6 1 1 1 1 $freed" ]; } \
    && ok "prune: sa and sd deleted (6 files, x.txt already absent), sb kept whole for its changed file, sc kept for its open file; closed" || bad "prune rc=$rc $line $(cat "$t/err")"
  { [ ! -e "$P/sa.jsonl" ] && [ ! -e "$P/sa/sub" ] && [ ! -e "$P/sa/subagents" ] && [ ! -e "$P/sa/keep/f3.txt" ] && [ -f "$P/sa/keep/new.txt" ] && [ -L "$P/sa/keep/link" ] \
    && [ -f "$P/sb.jsonl" ] && [ -f "$P/sb/g.txt" ] && [ -f "$P/sc.jsonl" ] && [ ! -e "$P/sd.jsonl" ] && [ ! -e "$P/sd" ] && [ -d "$P" ] && [ -f "$P/sb.jsonl" ]; } \
    && ok "emptied directories removed deepest first, a directory that is not empty left, a file and a link the manifest does not hold untouched" || bad "tree after prune: $(cd "$P" && find . | sort | tr '\n' ' ')"
  pl=$(python3 -I -c 'import json, sys; print([l for l in open(sys.argv[1]) if json.loads(l)["id"] == sys.argv[2]][-2].strip())' "$state/log.jsonl" "$rid")
  { [ "$(states_of "$rid")" = "uploading uploaded verified restorable pruned closed" ] && [ "$(js "$pl" 'r["state"]')" = pruned ] \
    && [ "$(js "$pl" '(r["client"], r["agent"], r["owner_word"]["object_type"], r["owner_word"]["native_key"], r["owner_word"]["namespace"]["instance"])')" = "('lead-cli', 'lead-agent', 'owner_word', 'w-mixed', 'vps://palantirkc')" ] \
    && [ "$(counts "$pl")" = "6 1 1 1 1 $freed" ]; } \
    && ok "the line pruned: deleted, kept_changed, kept_open, kept_with_session, already_absent, bytes_freed, client, agent and the word's id; then closed" || bad "pruned line $pl"
  ab=$(sed -n 's/^action apply --client lead-cli //p' "$t/ont-bodies.log" | tail -n 1)
  { [ "$(calls 'ont action apply --client lead-cli')" -eq 1 ] && [ "$(calls 'ont action validate --client lead-cli')" -eq 1 ] && [ "$(word_status w-mixed)" = used ] \
    && [ "$(js "$ab" '(r["action_type"], r["request_id"], r["role"], r["agent"], r["session"], r["parameters"]["act_class"], r["parameters"]["target"], r["parameters"]["owner_word"]["native_key"])')" = "('use_owner_word', '$rid-use-word', 'lead', 'lead-agent', 'sess-1', 'deletion', 'ap-archive:session-records:$rid', 'w-mixed')" ] \
    && ! grep -q '^ont-env ONT_ROLE=[^u]' "$FAKE_LOG" && ! grep -q 'env-agent' "$t/ont-bodies.log"; } \
    && ok "one apply of use_owner_word: --client given, role lead, the agent and session given (not ONT_AGENT), <id>-use-word; ONT_ROLE removed from every ont call; the word used" || bad "apply $ab $(grep '^ont-env' "$FAKE_LOG" | sort -u)"
  reset; pr w-mixed; r1=$rc; e1=$(cat "$t/err"); run close "$rid" --client lead-cli --agent lead-agent --session sess-2
  { [ "$r1" -eq 2 ] && [ "$e1" = '{"error":{"code":"record_not_restorable"}}' ] && [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["state"]')" = closed ] && [ "$(calls 'ont ')" -eq 0 ] && [ -f "$P/sb.jsonl" ]; } \
    && ok "a second prune of the closed record: record_not_restorable; close of it: exit 0, no store call" || bad "after closed $r1 $rc"
  # A /proc/<pid>/fd that cannot be read keeps every file (kept_open).
  record unreadable two_files
  word w-unreadable granted deletion "ap-archive:session-records:$rid"
  mkdir -p "$t/proc-bad/99"; echo x > "$t/proc-bad/99/fd"
  reset; AP_ARCHIVE_PROC=$t/proc-bad pr w-unreadable; line=$(out)
  { [ "$rc" -eq 0 ] && [ "$(counts "$line")" = "0 0 3 0 0 0" ] && [ -f "$P/s1.jsonl" ] && [ -f "$P/s1/sub/a.txt" ] && [ -f "$P/s2.jsonl" ]; } \
    && ok "an fd directory that cannot be read: every file kept as held open (kept_open), nothing deleted" || bad "unreadable proc rc=$rc $line"
}

# spec: specs/ap/archive.md#R26
test_prune_keeps_a_session_whole_when_one_file_changed() {
  mkwhole() { mk "$P/w.jsonl" '{"w":1,"cwd":"/tmp/test-unprotected"}' "$old"; mk "$P/w/a.txt" 'a' "$old"; mk "$P/w/b.txt" 'b of w' "$old"; mk "$P/w/c/d.txt" 'd' "$old"; }
  record whole mkwhole
  word w-whole granted deletion "ap-archive:session-records:$rid"
  printf 'more\n' >> "$P/w/b.txt"; touch -d "@$old" "$P/w/b.txt"   # the same mtime, another size
  snap "$t/p/whole" > "$t/snap.before"
  reset; pr w-whole; line=$(out)
  { [ "$rc" -eq 0 ] && [ "$(counts "$line")" = "0 1 0 3 0 0" ] && snap "$t/p/whole" | cmp -s - "$t/snap.before"; } \
    && ok "one file of a session changed in size: no file of that session deleted (kept_changed 1, kept_with_session 3)" || bad "whole rc=$rc $line"
}

# spec: specs/ap/archive.md#R26
test_a_session_changed_during_its_deletes_stops_and_counts() {
  mkduring() { mk "$P/s.jsonl" '{"s":1,"cwd":"/tmp/test-unprotected"}' "$old"; mk "$P/s/a.txt" 'a of s' "$old"; mk "$P/s/b.txt" 'b of s' "$old"; mk "$P/t.jsonl" '{"t":1,"cwd":"/tmp/test-unprotected"}' "$old"; mk "$P/t/c.txt" 'c of t' "$old"; }
  record during mkduring
  word w-during granted deletion "ap-archive:session-records:$rid"
  # A large scratch /proc makes each open-file test slow; a watcher appends to s/b.txt as soon as s/a.txt is gone,
  # between the delete of a.txt and the test of b.txt.
  python3 -I -c '
import os, sys
base, target = sys.argv[1], sys.argv[2]
for pid in range(1000, 1300):
    d = os.path.join(base, str(pid), "fd"); os.makedirs(d)
    for n in range(100):
        os.symlink(target, os.path.join(d, str(n)))' "$t/proc-big" "$t/recipient.pub"
  rm -f "$t/watch.ready" "$t/watch.done"
  python3 -I -c '
import os, sys, time
a, b, ready, done = sys.argv[1:5]
open(ready, "w").close()
end = time.time() + 100
while os.path.lexists(a):
    if time.time() > end:
        sys.exit(1)
    time.sleep(0.0002)
with open(b, "ab") as f:
    f.write(b"written during the deletes\n")
open(done, "w").close()' "$P/s/a.txt" "$P/s/b.txt" "$t/watch.ready" "$t/watch.done" &
  local watcher=$!
  while [ ! -e "$t/watch.ready" ]; do sleep 0.05; done
  freed=$(( $(stat -c %s "$P/s/a.txt") + $(stat -c %s "$P/t.jsonl") + $(stat -c %s "$P/t/c.txt") ))
  reset; AP_ARCHIVE_PROC=$t/proc-big pr w-during; line=$(out); wait "$watcher"
  { [ "$rc" -eq 0 ] && [ -e "$t/watch.done" ] && [ "$(counts "$line")" = "3 1 0 1 0 $freed" ] && [ ! -e "$P/s/a.txt" ] && [ -f "$P/s/b.txt" ] && [ -f "$P/s.jsonl" ] \
    && [ ! -e "$P/t.jsonl" ] && [ ! -e "$P/t" ] && [ -d "$P/s" ]; } \
    && ok "a file changed during its session's deletes: the session stops (a.txt deleted stays gone, b.txt kept_changed, s.jsonl kept_with_session); the next session t is deleted" || bad "during rc=$rc $line $(ls -A "$P" "$P/s" 2> /dev/null | tr '\n' ' ')"
}

# spec: specs/ap/archive.md#R28
# spec: specs/ap/archive.md#R29
# spec: specs/ap/archive.md#R30
# spec: specs/ap/archive.md#R35
test_close_applies_the_use_once_after_a_cut_prune() {
  record cut two_files
  word w-cut granted deletion "ap-archive:session-records:$rid"
  run close "$rid" --client lead-cli --agent lead-agent --session sess-1; r0=$rc; e0=$(cat "$t/err")
  run close no-such-id --client lead-cli --agent lead-agent --session sess-1
  { [ "$r0" -eq 2 ] && [ "$e0" = '{"error":{"code":"record_not_pruned"}}' ] && [ "$rc" -eq 2 ] && err_is unknown_record; } \
    && ok "close of a restorable record: record_not_pruned; of an unknown id: unknown_record (exit 2)" || bad "close refusals $r0 $rc"
  # The prune is cut after its apply went through: the record says pruned, the store holds the use.
  reset; { FAKE_APPLY=kill-after pr w-cut; } 2> /dev/null
  { [ "$rc" -eq 137 ] && [ "$(states_of "$rid")" = "uploading uploaded verified restorable pruned" ] && [ "$(word_status w-cut)" = used ] && [ ! -e "$P/s1.jsonl" ]; } \
    && ok "a prune cut after its apply: the record stays pruned" || bad "cut rc=$rc $(states_of "$rid")"
  reset; run close "$rid" --client lead-cli --agent other-agent --session sess-1; c1=$rc; e1=$(cat "$t/err")
  run close "$rid" --client other-cli --agent lead-agent --session sess-1; c2=$rc; e2=$(cat "$t/err")
  { [ "$c1$c2" = 22 ] && [ "$e1" = '{"error":{"code":"close_other_actor"}}' ] && [ "$e2" = "$e1" ] && [ "$(calls 'ont ')" -eq 0 ]; } \
    && ok "close by another client or agent: close_other_actor (exit 2), nothing applied" || bad "other actor $c1 $c2"
  reset; run close "$rid" --client lead-cli --agent lead-agent --session sess-9
  { [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["state"]')" = closed ] && [ "$(calls 'ont action apply --client lead-cli')" -eq 1 ] && [ "$(calls 'ont ')" -eq 1 ] \
    && [ "$(python3 -I -c 'import json, sys; print(len(json.load(open(sys.argv[1]))))' "$t/applied.json")" -ge 1 ] \
    && [ "$(states_of "$rid")" = "uploading uploaded verified restorable pruned closed" ]; } \
    && ok "close of the pruned record: one apply, answered already applied, the record closed; the store holds one use" || bad "close rc=$rc $(out) $(cat "$t/err")"
  lines_before=$(lines); reset; run close "$rid" --client lead-cli --agent lead-agent --session sess-1
  { [ "$rc" -eq 0 ] && [ "$(lines)" = "$lines_before" ] && [ "$(calls 'ont ')" -eq 0 ]; } && ok "a second close changes nothing and applies nothing" || bad "second close rc=$rc"
  # Cut before the apply, and an apply the store refuses: the record stays pruned, close uses the word once.
  record cut2 two_files
  word w-cut2 granted deletion "ap-archive:session-records:$rid"
  reset; { FAKE_APPLY=kill-before pr w-cut2; } 2> /dev/null; k=$rc
  reset; FAKE_APPLY=refuse run close "$rid" --client lead-cli --agent lead-agent --session sess-1; f1=$rc; e1=$(cat "$t/err"); o1=$(out)
  { [ "$k" -eq 137 ] && [ "$f1" -eq 3 ] && [ "$e1" = '{"error":{"code":"word_use_refused"}}' ] && [ "$(js "$o1" 'r["state"]')" = pruned ] \
    && [ "$(states_of "$rid")" = "uploading uploaded verified restorable pruned" ] && [ "$(word_status w-cut2)" = granted ]; } \
    && ok "an apply the store refuses: word_use_refused (exit 3), the record stays pruned" || bad "refused apply $k $f1 $e1"
  reset; run close "$rid" --client lead-cli --agent lead-agent --session sess-1
  { [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["state"]')" = closed ] && [ "$(word_status w-cut2)" = used ] && [ "$(calls 'ont action apply')" -eq 1 ]; } \
    && ok "close after a prune cut before its apply: the word used once, closed" || bad "close2 rc=$rc"
}

# spec: specs/ap/archive.md#R22
# spec: specs/ap/archive.md#R23
# spec: specs/ap/archive.md#R24
# spec: specs/ap/archive.md#R36
test_restore_refuses_an_unsafe_member_and_compares_sha256() {
  mkrest() { two_files; mk "$P/s1/sub/deep/b.bin" 'binary of s1' "$old"; }
  record rest mkrest
  local obj=$remote/$rid.tar.zst.gpg man=$t/rest.manifest
  python3 -I -c 'import gzip, sys; sys.stdout.buffer.write(gzip.decompress(open(sys.argv[1], "rb").read()))' "$state/$rid.manifest.gz" > "$man"
  lines_before=$(lines); mkdir -p "$t/into"; reset
  run restore "$rid" --key-file "$key" --into "$t/into"
  { [ "$rc" -eq 0 ] && [ ! -s "$t/err" ] && [ "$(js "$(out)" '(r["id"], r["state"], r["files"])')" = "('$rid', 'restorable', 4)" ] && [ "$(lines)" = "$lines_before" ] \
    && python3 -I -c '
import hashlib, json, os, sys
into = sys.argv[2]; rows = [json.loads(l) for l in open(sys.argv[1])]
for r in rows:
    p = os.path.join(into, r["path"]); st = os.lstat(p)
    assert hashlib.sha256(open(p, "rb").read()).hexdigest() == r["sha256"] and st.st_size == r["size"] and st.st_mtime_ns == r["mtime_ns"], p
files = [os.path.join(d, f) for d, _, fs in os.walk(into) for f in fs]
assert sorted(os.path.relpath(f, into) for f in files) == sorted(r["path"] for r in rows), files' "$man" "$t/into" \
    && [ "$(calls 'ont ')" -eq 0 ] && homes_gone; } \
    && ok "restore: every file of the manifest written below the directory at its path with its SHA-256, size and mtime, the manifest member not written; the record unchanged, no store call" || bad "restore rc=$rc $(out) $(cat "$t/err")"
  run restore "$rid" --into "$t/into" --key-file "$key"; n1=$rc; e1=$(cat "$t/err")
  run restore "$rid" --into "$t/no-such-dir" --key-file "$key"; n2=$rc; e2=$(cat "$t/err")
  run restore no-such-id --into "$t/no-such-dir" --key-file "$key"; n3=$rc; e3=$(cat "$t/err")
  mkdir -p "$t/into-a"; AP_BACKUP_CONFIG=$t/c-noremote.json run restore "$rid" --into "$t/into-a" --key-file "$key"
  { [ "$n1$n2$n3$rc" = 2222 ] && [ "$e1" = '{"error":{"code":"into_not_empty"}}' ] && [ "$e2" = "$e1" ] && [ "$e3" = '{"error":{"code":"unknown_record"}}' ] && err_is remote_missing; } \
    && ok "restore refuses a directory that is not empty or not there (into_not_empty), an unknown id, no remote (exit 2)" || bad "restore refusals $n1$n2$n3$rc"
  # A record that is only uploaded: record_not_verified (fresh state dir avoids Wave 19A delta_empty).
  minute=$((minute+1)); mkdir -m 0700 -p "$t/state-up-only"
  AP_ARCHIVE_STATE="$t/state-up-only" AP_ARCHIVE_ROOTS=$t/p/rest AP_ARCHIVE_NOW=$(printf '2026-12-11T13:%02d:00Z' "$minute") LSJSON_HIDE=1 run upload session-records; uid=$(js "$(out)" 'r["id"]')
  AP_ARCHIVE_STATE="$t/state-up-only" run restore "$uid" --into "$t/into-a" --key-file "$key"
  { [ "$rc" -eq 2 ] && err_is record_not_verified; } && ok "restore of an uploaded record: record_not_verified (exit 2)" || bad "restore uploaded rc=$rc"
  # Crafted objects: the record's manifest first, then a member that escapes, a link, or a file whose SHA-256 differs.
  cp -- "$obj" "$t/rest.obj"; lines_before=$(lines)
  craft() {
    python3 -I -c '
import io, subprocess, sys, tarfile
man, mode, out, digest = sys.argv[1:5]
data = open(man, "rb").read(); buf = io.BytesIO()
with tarfile.open(fileobj=buf, mode="w", format=tarfile.PAX_FORMAT) as tf:
    def add(name, payload, kind=tarfile.REGTYPE, link=""):
        ti = tarfile.TarInfo(name); ti.size = len(payload) if kind == tarfile.REGTYPE else 0; ti.type = kind; ti.linkname = link
        tf.addfile(ti, io.BytesIO(payload) if kind == tarfile.REGTYPE else None)
    add("manifest.jsonl", data)
    first = __import__("json").loads(data.splitlines()[0])
    if mode == "dotdot":
        add("../escape.txt", b"escaped")
    elif mode == "absolute":
        add("/" + out.lstrip("/") + ".abs", b"absolute")
    elif mode == "link":
        add(first["path"], b"", tarfile.SYMTYPE, "/etc/hostname")
    elif mode == "fifo":
        add(first["path"], b"", tarfile.FIFOTYPE)
    else:
        add(first["path"], b"X" * first["size"])
plain = subprocess.run(["zstd", "-q", "-c"], input=buf.getvalue(), capture_output=True, check=True).stdout
rot = bytes((b + 128) % 256 for b in range(256))
open(out, "wb").write(b"\x85FAKEPGP " + digest.encode() + b"\n" + plain.translate(rot))' "$man" "$1" "$obj" "$rcp_sha"
  }
  local got="" mode
  for mode in dotdot absolute link fifo differ; do
    craft "$mode"; rm -rf "$t/into-u"; mkdir -p "$t/into-u"; run restore "$rid" --into "$t/into-u" --key-file "$key"
    got="$got $mode:$rc:$(sed -n 's/.*"code":"\([a-z_]*\)".*/\1/p' "$t/err"):$(find "$t/into-u" -mindepth 1 -type f | wc -l)"
  done
  cp -- "$t/rest.obj" "$obj"
  { [ "$got" = " dotdot:3:member_unsafe:0 absolute:3:member_unsafe:0 link:3:member_unsafe:0 fifo:3:member_unsafe:0 differ:3:restore_mismatch:1" ] \
    && [ ! -e "$t/escape.txt" ] && [ ! -e "$t/p/escape.txt" ] && [ ! -e "$obj.abs" ] && [ "$(lines)" = "$lines_before" ] && homes_gone; } \
    && ok "restore: a member with .., an absolute path, a link or a FIFO is member_unsafe (exit 3, not written, nothing after it); a SHA-256 that differs restore_mismatch; the record unchanged" || bad "unsafe:$got"
}

# spec: specs/ap/archive.md#R21
test_no_gpg_agent_outlives_the_verb() {
  # A gpgconf that records whether the home it is given still exists when it is called.
  mkdir -p "$t/bin-gpgconf"
  printf '#!/usr/bin/env bash\n[ -d "$2" ] && s=present || s=absent\necho "gpgconf-call $* $s" >> "$FAKE_LOG"\n' > "$t/bin-gpgconf/gpgconf"; chmod +x "$t/bin-gpgconf/gpgconf"
  local P0=$PATH; PATH="$t/bin-gpgconf:$PATH"
  reset; minute=$((minute+1)); mkdir -p "$t/p/agent/projects/p"; P=$t/p/agent/projects/p; two_files
  AP_ARCHIVE_ROOTS=$t/p/agent AP_ARCHIVE_NOW=$(printf '2026-12-11T13:%02d:00Z' "$minute") run upload session-records; rid=$(js "$(out)" 'r["id"]'); u=$rc
  run check-restore "$rid" --key-file "$key"; c=$rc
  mkdir -p "$t/into-g"; run restore "$rid" --into "$t/into-g" --key-file "$key"; r=$rc
  PATH=$P0
  local homes; homes=$(sed -n 's|^home ||p' "$FAKE_LOG" | sort -u)
  { [ "$u$c$r" = 000 ] && [ "$(printf '%s\n' "$homes" | grep -c .)" -eq 3 ] \
    && ! printf '%s\n' "$homes" | while read -r h; do grep -qx "gpgconf-call --homedir $h --kill all present" "$FAKE_LOG" && [ ! -e "$h" ] || echo "$h"; done | grep -q .; } \
    && ok "upload, check-restore and restore: gpgconf --homedir <home> --kill all before each GnuPG home of the run is removed; no home left" || bad "gpg agent $u$c$r $(grep gpgconf-call "$FAKE_LOG")"
}

# spec: specs/ap/archive.md#R40
test_task_dirs_plan_upload_verify_and_prune() {
  local work=$t/work td_remote=$t/remote/r/vps-task-dirs-enc td_state=$t/state-td
  local old8=$(( $(ep 2026-12-11T14:00:00Z) - 8 * 86400 ))
  local new2=$(( $(ep 2026-12-11T14:00:00Z) - 2 * 86400 ))
  mkdir -p "$work" "$t/proc-td" "$t/git-remotes"
  # 1. Eligible old dir (with a skipped symlink inside)
  mk "$work/eligible-old/notes.txt" 'eligible content' "$old8"
  ln -s /etc/hostname "$work/eligible-old/ext-link"
  # 2. Eligible old dir with a clean pushed git repo
  mkdir -p "$work/eligible-git/wt"
  git init -q --bare "$t/git-remotes/clean.git"
  git init -q -b main "$work/eligible-git/wt"
  git -C "$work/eligible-git/wt" config user.email t@example.com
  git -C "$work/eligible-git/wt" config user.name t
  git -C "$work/eligible-git/wt" remote add origin "$t/git-remotes/clean.git"
  mk "$work/eligible-git/wt/a.txt" 'clean git file' "$old8"
  git -C "$work/eligible-git/wt" add a.txt
  git -C "$work/eligible-git/wt" commit -q -m init
  git -C "$work/eligible-git/wt" push -q -u origin main
  find "$work/eligible-git" -exec touch -h -d "@$old8" {} +
  # 3. Protected edu-lessons
  mk "$work/edu-lessons/keep.txt" 'lesson' "$old8"
  # 4. Recent dir (< 7 days)
  mk "$work/recent-dir/now.txt" 'fresh' "$new2"
  # 5. Open intent dir
  mk "$work/open-intent-dir/a.txt" 'open' "$old8"
  # 6. Held by unit->intent active hold
  mk "$work/held-unit-dir/a.txt" 'held' "$old8"
  # 7. Protected by hold effect text
  mk "$work/effect-protected/a.txt" 'protected' "$old8"
  # 8. Symlink task dir escaping root
  mk "$t/escape-target/x.txt" 'escape' "$old8"
  ln -s "$t/escape-target" "$work/symlink-dir"
  # 9. Running process cwd
  mk "$work/cwd-busy/a.txt" 'busy' "$old8"
  mkdir -p "$t/proc-td/555"
  ln -s "$work/cwd-busy" "$t/proc-td/555/cwd"
  # 10. Dirty git worktree
  mkdir -p "$work/dirty-git/wt"
  git init -q --bare "$t/git-remotes/dirty.git"
  git init -q -b main "$work/dirty-git/wt"
  git -C "$work/dirty-git/wt" config user.email t@example.com
  git -C "$work/dirty-git/wt" config user.name t
  git -C "$work/dirty-git/wt" remote add origin "$t/git-remotes/dirty.git"
  mk "$work/dirty-git/wt/a.txt" 'init' "$old8"
  git -C "$work/dirty-git/wt" add a.txt
  git -C "$work/dirty-git/wt" commit -q -m init
  git -C "$work/dirty-git/wt" push -q -u origin main
  printf 'dirty\n' >> "$work/dirty-git/wt/a.txt"
  find "$work/dirty-git" -exec touch -h -d "@$old8" {} +
  # 11. Untracked non-ignored file in git worktree
  mkdir -p "$work/untracked-git/wt"
  git init -q --bare "$t/git-remotes/untracked.git"
  git init -q -b main "$work/untracked-git/wt"
  git -C "$work/untracked-git/wt" config user.email t@example.com
  git -C "$work/untracked-git/wt" config user.name t
  git -C "$work/untracked-git/wt" remote add origin "$t/git-remotes/untracked.git"
  mk "$work/untracked-git/wt/a.txt" 'init' "$old8"
  git -C "$work/untracked-git/wt" add a.txt
  git -C "$work/untracked-git/wt" commit -q -m init
  git -C "$work/untracked-git/wt" push -q -u origin main
  mk "$work/untracked-git/wt/untracked.txt" 'untracked' "$old8"
  find "$work/untracked-git" -exec touch -h -d "@$old8" {} +
  # 12. Detached HEAD git worktree
  mkdir -p "$work/detached-git/wt"
  git init -q --bare "$t/git-remotes/detached.git"
  git init -q -b main "$work/detached-git/wt"
  git -C "$work/detached-git/wt" config user.email t@example.com
  git -C "$work/detached-git/wt" config user.name t
  git -C "$work/detached-git/wt" remote add origin "$t/git-remotes/detached.git"
  mk "$work/detached-git/wt/a.txt" 'init' "$old8"
  git -C "$work/detached-git/wt" add a.txt
  git -C "$work/detached-git/wt" commit -q -m init
  git -C "$work/detached-git/wt" push -q -u origin main
  git -C "$work/detached-git/wt" checkout -q --detach HEAD
  find "$work/detached-git" -exec touch -h -d "@$old8" {} +
  # 13. Unpushed commit git worktree
  mkdir -p "$work/unpushed-git/wt"
  git init -q --bare "$t/git-remotes/unpushed.git"
  git init -q -b main "$work/unpushed-git/wt"
  git -C "$work/unpushed-git/wt" config user.email t@example.com
  git -C "$work/unpushed-git/wt" config user.name t
  git -C "$work/unpushed-git/wt" remote add origin "$t/git-remotes/unpushed.git"
  mk "$work/unpushed-git/wt/a.txt" 'init' "$old8"
  git -C "$work/unpushed-git/wt" add a.txt
  git -C "$work/unpushed-git/wt" commit -q -m init
  git -C "$work/unpushed-git/wt" push -q -u origin main
  mk "$work/unpushed-git/wt/b.txt" 'unpushed' "$old8"
  git -C "$work/unpushed-git/wt" add b.txt
  git -C "$work/unpushed-git/wt" commit -q -m local
  find "$work/unpushed-git" -exec touch -h -d "@$old8" {} +

  # Write fake store.json with open intent, closed intent (held by unit), and effect hold
  python3 -I -c '
import json, sys
work, out = sys.argv[1], sys.argv[2]
NS = {"instance": "vps://palantirkc", "account": "root"}
v = lambda x: {"kind": "value", "value": x}
def obj(ot, k, fields):
    return {"id": {"object_type": ot, "namespace": NS, "native_key": k}, "head": {"revision": "r1", "fields": fields}}
store = {
  "intent": [
    obj("intent", "i-open", {"status": v("confirmed"), "directory": v(work + "/open-intent-dir")}),
    obj("intent", "i-closed-held", {"status": v("met"), "directory": v(work + "/held-unit-dir")}),
    obj("intent", "i-closed-ok", {"status": v("retired"), "directory": v(work + "/eligible-old")}),
  ],
  "unit": [
    {"id": {"object_type": "unit", "namespace": NS, "native_key": "u-held"},
     "head": "r1", "observations": [{"revision": "r1", "fields": {"intent": v({"object_type": "intent", "namespace": NS, "native_key": "i-closed-held"})}}]},
  ],
  "hold": [
    obj("hold", "h-unit", {"status": v("active"), "subject": v({"object_type": "unit", "namespace": NS, "native_key": "u-held"}), "effect": v("freeze unit")}),
    obj("hold", "h-effect", {"status": v("active"), "effect": v("protected edits in effect-protected")}),
  ],
}
json.dump(store, open(out, "w"))' "$work" "$t/store.json"

  # Unqualified store answer refuses with store_unqualified (exit 2)
  reset
  AP_ARCHIVE_WORK=$work AP_ARCHIVE_PROC=$t/proc-td AP_ARCHIVE_STATE=$td_state FAKE_UNQUALIFIED=1 run plan task-dirs
  { [ "$rc" -eq 2 ] && err_is store_unqualified && [ ! -s "$t/out" ]; } \
    && ok "task-dirs: unqualified store answer refuses store_unqualified (exit 2)" || bad "task-dirs unqualified rc=$rc $(cat "$t/err")"

  # plan lists standing holds with non-empty effect as resolved (unresolved_holds == []) while still excluding effect-protected
  python3 -I -c '
import json, sys
p = sys.argv[1]; s = json.load(open(p)); NS = {"instance": "vps://palantirkc", "account": "root"}
v = lambda x: {"kind": "value", "value": x}
s["hold"].append({"id": {"object_type": "hold", "namespace": NS, "native_key": "h-host"},
                  "head": {"revision": "r1", "fields": {"status": v("active"), "subject": v({"object_type": "host", "namespace": NS, "native_key": "vps"}), "effect": v("Change of the protected uncommitted edits (education-dc-gang-a AGENTS.md and README.md, agent-vps-operations AGENTS.md, custody and audit worktrees, /root/.hindsight-recovery)")}}})
json.dump(s, open(p, "w"))' "$t/store.json"

  # Verify effect_matches protects education-dc-gang-a and agent-vps-operations from the act-rq-ef1b89b7-style standing effect
  python3 -I -c '
import importlib.machinery, importlib.util, sys
loader = importlib.machinery.SourceFileLoader("ap_archive", sys.argv[1])
spec = importlib.util.spec_from_loader("ap_archive", loader)
m = importlib.util.module_from_spec(spec); loader.exec_module(m)
effs = ["Change of the protected uncommitted edits (education-dc-gang-a AGENTS.md and README.md, agent-vps-operations AGENTS.md, custody and audit worktrees, /root/.hindsight-recovery)"]
assert m.effect_matches("education-dc-gang-a", "/root/workspace/work/education-dc-gang-a", effs)
assert m.effect_matches("agent-vps-operations", "/root/workspace/work/agent-vps-operations", effs)
assert not m.effect_matches("unrelated-dir", "/root/workspace/work/unrelated-dir", effs)
' "$tool" \
    && ok "task-dirs effect_matches: protects education-dc-gang-a and agent-vps-operations under standing hold effect" || bad "effect_matches failed"

  reset
  AP_ARCHIVE_WORK=$work AP_ARCHIVE_PROC=$t/proc-td AP_ARCHIVE_STATE=$td_state run plan task-dirs
  local td_plan; td_plan=$(out)
  { [ "$rc" -eq 0 ] && [ "$(js "$td_plan" 'r["class"]')" = task-dirs ] && [ "$(js "$td_plan" 'r["sessions"]')" = 2 ] \
    && [ "$(js "$td_plan" 'r["links_skipped"]')" = 1 ] && [ "$(js "$td_plan" 'r["unresolved_holds"]')" = "[]" ] \
    && [ ! -e "$td_state" ]; } \
    && ok "task-dirs plan: selects only eligible-old and eligible-git (2 dirs, 1 link skipped), standing program/host holds resolved" || bad "task-dirs plan rc=$rc $td_plan $(cat "$t/err")"

  # Standing hold with EMPTY effect STILL fails closed (holds_unresolved, exit 2)
  python3 -I -c '
import json, sys
p = sys.argv[1]; s = json.load(open(p)); NS = {"instance": "vps://palantirkc", "account": "root"}
v = lambda x: {"kind": "value", "value": x}
s["hold"].append({"id": {"object_type": "hold", "namespace": NS, "native_key": "h-empty"},
                  "head": {"revision": "r1", "fields": {"status": v("active"), "effect": v("   ")}}})
json.dump(s, open(p, "w"))' "$t/store.json"
  reset
  AP_ARCHIVE_WORK=$work AP_ARCHIVE_PROC=$t/proc-td AP_ARCHIVE_STATE=$td_state run plan task-dirs
  { [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["unresolved_holds"]')" = "['h-empty']" ]; } \
    && ok "task-dirs plan: standing hold with empty effect stays unresolved" || bad "task-dirs empty effect plan rc=$rc $(out) $(cat "$t/err")"
  reset
  AP_ARCHIVE_WORK=$work AP_ARCHIVE_PROC=$t/proc-td AP_ARCHIVE_STATE=$td_state run upload task-dirs
  { [ "$rc" -eq 2 ] && err_is holds_unresolved && [ ! -s "$t/out" ] && [ ! -e "$td_state/log.jsonl" ]; } \
    && ok "task-dirs upload: refuses holds_unresolved (exit 2) on empty-effect standing hold" || bad "task-dirs empty holds_unresolved rc=$rc $(cat "$t/err")"

  # Unresolved intent hold (missing directory) STILL fails closed (holds_unresolved, exit 2)
  python3 -I -c '
import json, sys
p = sys.argv[1]; s = json.load(open(p)); NS = {"instance": "vps://palantirkc", "account": "root"}
v = lambda x: {"kind": "value", "value": x}
s["hold"][-1] = {"id": {"object_type": "hold", "namespace": NS, "native_key": "h-missing-intent"},
                 "head": {"revision": "r1", "fields": {"status": v("active"), "subject": v({"object_type": "intent", "namespace": NS, "native_key": "i-missing"}), "effect": v("missing intent")}}}
json.dump(s, open(p, "w"))' "$t/store.json"
  reset
  AP_ARCHIVE_WORK=$work AP_ARCHIVE_PROC=$t/proc-td AP_ARCHIVE_STATE=$td_state run plan task-dirs
  { [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["unresolved_holds"]')" = "['h-missing-intent']" ]; } \
    && ok "task-dirs plan: unresolved intent hold stays in unresolved_holds" || bad "task-dirs missing intent plan rc=$rc $(out) $(cat "$t/err")"
  reset
  AP_ARCHIVE_WORK=$work AP_ARCHIVE_PROC=$t/proc-td AP_ARCHIVE_STATE=$td_state run upload task-dirs
  { [ "$rc" -eq 2 ] && err_is holds_unresolved && [ ! -s "$t/out" ] && [ ! -e "$td_state/log.jsonl" ]; } \
    && ok "task-dirs upload: refuses holds_unresolved (exit 2) on unresolved intent hold" || bad "task-dirs missing intent holds_unresolved rc=$rc $(cat "$t/err")"

  # Drop only the unresolved intent hold, keeping standing h-effect (subject=None) and h-host (subject=host):
  # upload now proceeds while still excluding effect-protected!
  python3 -I -c '
import json, sys
p = sys.argv[1]; s = json.load(open(p))
s["hold"] = [h for h in s["hold"] if h["id"]["native_key"] != "h-missing-intent"]
json.dump(s, open(p, "w"))' "$t/store.json"

  reset
  AP_ARCHIVE_WORK=$work AP_ARCHIVE_PROC=$t/proc-td AP_ARCHIVE_STATE=$td_state run upload task-dirs
  local td_rec td_id
  td_rec=$(out); td_id=$(js "$td_rec" 'r["id"]')
  { [ "$rc" -eq 0 ] && [ "$(js "$td_rec" 'r["state"]')" = verified ] && [ "$(js "$td_rec" 'r["sessions"]')" = 2 ] \
    && [ "$(js "$td_rec" 'r["remote"]')" = "r:vps-task-dirs-enc/$td_id.tar.zst.gpg" ] \
    && [ "$(head -c 1 "$td_remote/$td_id.tar.zst.gpg" | od -An -tx1 | tr -d ' ')" = 85 ]; } \
    && ok "task-dirs upload: encrypted archive verified on vps-task-dirs-enc (ciphertext 0x85)" || bad "task-dirs upload rc=$rc $td_rec $(cat "$t/err")"

  # Manifest contains ONLY eligible-old and eligible-git
  local td_paths
  td_paths=$(python3 -I -c 'import gzip, json, sys; print("\n".join(json.loads(l)["path"] for l in gzip.decompress(open(sys.argv[1], "rb").read()).splitlines()))' "$td_state/$td_id.manifest.gz")
  { echo "$td_paths" | grep -q 'eligible-old/notes.txt' && echo "$td_paths" | grep -q 'eligible-git/wt/a.txt' \
    && ! echo "$td_paths" | grep -qE 'edu-lessons|recent-dir|open-intent-dir|held-unit-dir|effect-protected|symlink-dir|escape-target|cwd-busy|dirty-git|untracked-git|detached-git|unpushed-git'; } \
    && ok "task-dirs manifest: excludes edu-lessons, recent, open-intent, held-unit, effect, symlink, cwd-busy, dirty/untracked/detached/unpushed git" || bad "task-dirs manifest paths: $td_paths"

  # check-restore -> restorable, then test work_root_differs refusal, then prune under owner word -> closed
  reset
  AP_ARCHIVE_WORK=$work AP_ARCHIVE_PROC=$t/proc-td AP_ARCHIVE_STATE=$td_state run check-restore "$td_id" --key-file "$key"
  [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["state"]')" = restorable ] || bad "task-dirs check-restore rc=$rc $(cat "$t/err")"
  word w-td granted deletion "ap-archive:task-dirs:$td_id"
  # P1 regression: AP_ARCHIVE_WORK changed between upload and prune -> refused work_root_differs
  reset
  AP_ARCHIVE_WORK=$t/other-work AP_ARCHIVE_PROC=$t/proc-td AP_ARCHIVE_STATE=$td_state run prune "$td_id" --owner-word w-td --client lead-cli --agent lead-agent --session sess-td
  { [ "$rc" -eq 2 ] && err_is work_root_differs && [ ! -s "$t/out" ] && [ "$(calls 'ont ')" -eq 0 ] && [ -f "$work/eligible-old/notes.txt" ]; } \
    && ok "task-dirs prune: AP_ARCHIVE_WORK mismatch refuses work_root_differs (exit 2), no store call, nothing deleted" || bad "task-dirs work_root_differs rc=$rc $(cat "$t/err")"
  # P1 regression: task dir becomes protected (open intent) + dirty git worktree + /proc cwd between upload and prune -> whole dir preserved
  local work_re=$t/work-recheck td_state_re=$t/state-td-re
  mkdir -p "$work_re" "$t/proc-td-re" "$t/git-remotes-re"
  mk "$work_re/recheck-intent/a.txt" 'intent' "$old8"
  mk "$work_re/recheck-cwd/a.txt" 'cwd' "$old8"
  mkdir -p "$work_re/recheck-git/wt"
  git init -q --bare "$t/git-remotes-re/clean.git"
  git init -q -b main "$work_re/recheck-git/wt"
  git -C "$work_re/recheck-git/wt" config user.email t@example.com
  git -C "$work_re/recheck-git/wt" config user.name t
  git -C "$work_re/recheck-git/wt" remote add origin "$t/git-remotes-re/clean.git"
  mk "$work_re/recheck-git/wt/a.txt" 'clean' "$old8"
  git -C "$work_re/recheck-git/wt" add a.txt
  git -C "$work_re/recheck-git/wt" commit -q -m init
  git -C "$work_re/recheck-git/wt" push -q -u origin main
  find "$work_re/recheck-git" -exec touch -h -d "@$old8" {} +
  # Use a store with no unresolved holds for work_re
  python3 -I -c 'import json, sys; json.dump({"intent": [], "hold": [], "unit": []}, open(sys.argv[1], "w"))' "$t/store-re.json"
  cp "$t/store.json" "$t/store.saved"
  cp "$t/store-re.json" "$t/store.json"
  reset
  AP_ARCHIVE_WORK=$work_re AP_ARCHIVE_PROC=$t/proc-td-re AP_ARCHIVE_STATE=$td_state_re AP_ARCHIVE_NOW=2026-12-11T14:20:00Z run upload task-dirs
  local re_id; re_id=$(js "$(out)" 'r["id"]')
  AP_ARCHIVE_WORK=$work_re AP_ARCHIVE_PROC=$t/proc-td-re AP_ARCHIVE_STATE=$td_state_re run check-restore "$re_id" --key-file "$key"
  [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["state"]')" = restorable ] || bad "task-dirs recheck check-restore rc=$rc"
  # Now after upload: recheck-intent gets an open intent, recheck-cwd gets a /proc cwd, recheck-git gets a dirty untracked file
  python3 -I -c '
import json, sys
NS = {"instance": "vps://palantirkc", "account": "root"}
v = lambda x: {"kind": "value", "value": x}
json.dump({"intent": [{"id": {"object_type": "intent", "namespace": NS, "native_key": "i-new"}, "head": {"revision": "r1", "fields": {"status": v("confirmed"), "directory": v(sys.argv[2] + "/recheck-intent")}}}], "hold": [], "unit": []}, open(sys.argv[1], "w"))' "$t/store.json" "$work_re"
  mkdir -p "$t/proc-td-re/888"
  ln -s "$work_re/recheck-cwd" "$t/proc-td-re/888/cwd"
  mk "$work_re/recheck-git/wt/new-untracked.txt" 'dirty now' "$old8"
  word w-td-re granted deletion "ap-archive:task-dirs:$re_id"
  reset
  AP_ARCHIVE_WORK=$work_re AP_ARCHIVE_PROC=$t/proc-td-re AP_ARCHIVE_STATE=$td_state_re run prune "$re_id" --owner-word w-td-re --client lead-cli --agent lead-agent --session sess-re
  { [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["deleted"]')" = 0 ] && [ "$(js "$(out)" 'r["kept_with_session"]')" -gt 0 ] \
    && [ -f "$work_re/recheck-intent/a.txt" ] && [ -f "$work_re/recheck-cwd/a.txt" ] && [ -f "$work_re/recheck-git/wt/a.txt" ]; } \
    && ok "task-dirs prune: re-checks open intent, /proc cwd and dirty git worktree; preserves all 3 whole dirs (0 deleted)" || bad "task-dirs recheck prune rc=$rc $(out) $(cat "$t/err")"
  cp "$t/store.saved" "$t/store.json"
  # P2 regression: another class's uploading record is NOT abandoned when upload task-dirs runs
  python3 -I -c '
import json, sys
p = sys.argv[1]
rec = {"id": "session-records-older-14d-20261211T120000Z-deadbeef", "class": "session-records", "cutoff": "2026-11-27T12:00:00Z", "sessions": 1, "files": 1, "bytes": 1, "links_skipped": 0, "remote": "r:vps-session-records-enc/x.tar.zst.gpg", "remote_id": "", "md5": "", "remote_bytes": None, "sha256": "00", "recipient_sha256": "00", "state": "uploading"}
open(p, "a").write(json.dumps(rec, separators=(",", ":")) + "\n")' "$td_state/log.jsonl"
  reset
  AP_ARCHIVE_WORK=$work AP_ARCHIVE_PROC=$t/proc-td AP_ARCHIVE_STATE=$td_state run prune "$td_id" --owner-word w-td --client lead-cli --agent lead-agent --session sess-td
  { [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["state"]')" = closed ] \
    && [ "$(js "$(out)" 'r["deleted"]')" = 30 ] \
    && [ ! -e "$work/eligible-git/wt/a.txt" ] && [ ! -e "$work/eligible-old/notes.txt" ] \
    && [ -z "$(find "$work/eligible-git" "$work/eligible-old" -type f)" ] \
    && [ -d "$work/edu-lessons" ] && [ -d "$work/recent-dir" ] && [ -d "$work/open-intent-dir" ] \
    && [ -d "$work/held-unit-dir" ] && [ -d "$work/effect-protected" ] && [ -L "$work/symlink-dir" ] \
    && [ -d "$work/cwd-busy" ] && [ -d "$work/dirty-git" ] && [ -d "$work/untracked-git" ] \
    && [ -d "$work/detached-git" ] && [ -d "$work/unpushed-git" ] && [ -L "$work/eligible-old/ext-link" ]; } \
    && ok "task-dirs prune: all 30 manifest files removed, eligible-old symlink kept, all excluded dirs untouched; closed" || bad "task-dirs prune rc=$rc $(out) $(cat "$t/err")"
  reset
  AP_ARCHIVE_WORK=$work AP_ARCHIVE_PROC=$t/proc-td AP_ARCHIVE_STATE=$td_state AP_ARCHIVE_NOW=2026-12-11T14:25:00Z run upload task-dirs
  local other_state
  other_state=$(python3 -I -c 'import json, sys; recs = {}; [recs.__setitem__(r["id"], r) for r in (json.loads(l) for l in open(sys.argv[1]))]; print(recs["session-records-older-14d-20261211T120000Z-deadbeef"]["state"])' "$td_state/log.jsonl")
  { [ "$rc" -eq 0 ] && [ "$other_state" = uploading ]; } \
    && ok "task-dirs upload: leaves another class's uploading record untouched (not abandoned)" || bad "task-dirs cross-class abandon rc=$rc other_state=$other_state"
}

# spec: specs/ap/archive.md#R40
# spec: specs/ap/archive.md#R27
test_task_dirs_mid_prune_recheck_and_partial_git_retry() {
  local old8=$(( $(ep 2026-12-11T14:00:00Z) - 8 * 86400 ))
  # P1 regression (r2): mid-prune protection change (intent + /proc cwd) and mid-prune store failure
  local work_mid=$t/work-mid td_state_mid=$t/state-td-mid proc_mid=$t/proc-td-mid
  mkdir -p "$work_mid" "$proc_mid" "$t/bin-mid"
  mk "$work_mid/dir-a/a.txt" 'alpha' "$old8"
  mk "$work_mid/dir-b/b.txt" 'beta' "$old8"
  mk "$work_mid/dir-c/c.txt" 'gamma' "$old8"
  cp "$t/store.json" "$t/store.mid-saved"
  python3 -I -c 'import json, sys; json.dump({"intent": [], "hold": [], "unit": []}, open(sys.argv[1], "w"))' "$t/store.json"
  reset
  AP_ARCHIVE_WORK=$work_mid AP_ARCHIVE_PROC=$proc_mid AP_ARCHIVE_STATE=$td_state_mid AP_ARCHIVE_NOW=2026-12-11T14:30:00Z run upload task-dirs
  local mid_id; mid_id=$(js "$(out)" 'r["id"]')
  AP_ARCHIVE_WORK=$work_mid AP_ARCHIVE_PROC=$proc_mid AP_ARCHIVE_STATE=$td_state_mid run check-restore "$mid_id" --key-file "$key"
  [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["state"]')" = restorable ] || bad "task-dirs mid check-restore rc=$rc"
  word w-td-mid granted deletion "ap-archive:task-dirs:$mid_id"
  cat > "$t/bin-mid/ont" <<'WRAP'
#!/usr/bin/env bash
if [ ! -e "$MID_A" ] && [ ! -e "$MID_FLAG" ]; then
  : > "$MID_FLAG"
  python3 -I -c '
import json, sys
p, dir_b = sys.argv[1], sys.argv[2]
NS = {"instance": "vps://palantirkc", "account": "root"}
v = lambda x: {"kind": "value", "value": x}
json.dump({"intent": [{"id": {"object_type": "intent", "namespace": NS, "native_key": "i-mid"},
                       "head": {"revision": "r1", "fields": {"status": v("confirmed"), "directory": v(dir_b)}}}],
           "hold": [], "unit": []}, open(p, "w"))' "$FAKE_DIR/store.json" "$MID_B"
  mkdir -p "$MID_PROC/999"
  ln -s "$MID_C" "$MID_PROC/999/cwd"
fi
exec "$FAKE_BIN/ont" "$@"
WRAP
  chmod +x "$t/bin-mid/ont"
  local P0=$PATH
  reset
  PATH="$t/bin-mid:$PATH" FAKE_BIN="$fake" MID_A="$work_mid/dir-a/a.txt" MID_B="$work_mid/dir-b" MID_C="$work_mid/dir-c" MID_PROC="$proc_mid" MID_FLAG="$t/mid-triggered" \
    AP_ARCHIVE_WORK=$work_mid AP_ARCHIVE_PROC=$proc_mid AP_ARCHIVE_STATE=$td_state_mid \
    run prune "$mid_id" --owner-word w-td-mid --client lead-cli --agent lead-agent --session sess-mid
  PATH=$P0
  local mid_out; mid_out=$(out)
  { [ "$rc" -eq 0 ] && [ -e "$t/mid-triggered" ] && [ "$(js "$mid_out" 'r["state"]')" = closed ] \
    && [ "$(js "$mid_out" 'r["deleted"]')" = 1 ] && [ "$(js "$mid_out" 'r["kept_with_session"]')" = 2 ] \
    && [ "$(js "$mid_out" 'r["already_absent"]')" = 0 ] \
    && [ ! -e "$work_mid/dir-a/a.txt" ] && [ -f "$work_mid/dir-b/b.txt" ] && [ -f "$work_mid/dir-c/c.txt" ]; } \
    && ok "task-dirs prune: mid-prune new open intent and /proc cwd protect dir-b and dir-c after dir-a is deleted" \
    || bad "task-dirs mid-prune protect rc=$rc $mid_out $(cat "$t/err")"

  # P1 regression (r2): mid-prune store failure (unqualified) fails exit 3, leaves restorable and word granted
  local work_mf=$t/work-mid-fail td_state_mf=$t/state-td-mf proc_mf=$t/proc-td-mf
  mkdir -p "$work_mf" "$proc_mf" "$t/bin-mid-fail"
  mk "$work_mf/dir-a/a.txt" 'alpha' "$old8"
  mk "$work_mf/dir-b/b.txt" 'beta' "$old8"
  python3 -I -c 'import json, sys; json.dump({"intent": [], "hold": [], "unit": []}, open(sys.argv[1], "w"))' "$t/store.json"
  reset
  AP_ARCHIVE_WORK=$work_mf AP_ARCHIVE_PROC=$proc_mf AP_ARCHIVE_STATE=$td_state_mf AP_ARCHIVE_NOW=2026-12-11T14:35:00Z run upload task-dirs
  local mf_id; mf_id=$(js "$(out)" 'r["id"]')
  AP_ARCHIVE_WORK=$work_mf AP_ARCHIVE_PROC=$proc_mf AP_ARCHIVE_STATE=$td_state_mf run check-restore "$mf_id" --key-file "$key"
  [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["state"]')" = restorable ] || bad "task-dirs mid-fail check-restore rc=$rc"
  word w-td-mf granted deletion "ap-archive:task-dirs:$mf_id"
  cat > "$t/bin-mid-fail/ont" <<'WRAP'
#!/usr/bin/env bash
if [ ! -e "$MID_A" ]; then
  export FAKE_UNQUALIFIED=1
fi
exec "$FAKE_BIN/ont" "$@"
WRAP
  chmod +x "$t/bin-mid-fail/ont"
  reset
  PATH="$t/bin-mid-fail:$PATH" FAKE_BIN="$fake" MID_A="$work_mf/dir-a/a.txt" \
    AP_ARCHIVE_WORK=$work_mf AP_ARCHIVE_PROC=$proc_mf AP_ARCHIVE_STATE=$td_state_mf \
    run prune "$mf_id" --owner-word w-td-mf --client lead-cli --agent lead-agent --session sess-mf
  PATH=$P0
  local mf_state
  mf_state=$(python3 -I -c 'import json, sys; recs = {}; [recs.__setitem__(r["id"], r) for r in (json.loads(l) for l in open(sys.argv[1]))]; print(recs[sys.argv[2]]["state"])' "$td_state_mf/log.jsonl" "$mf_id")
  { [ "$rc" -eq 3 ] && err_is store_unqualified && [ "$mf_state" = restorable ] \
    && [ "$(word_status w-td-mf)" = granted ] && [ ! -e "$work_mf/dir-a/a.txt" ] && [ -f "$work_mf/dir-b/b.txt" ]; } \
    && ok "task-dirs prune: mid-prune store_unqualified fails exit 3, leaves record restorable and word granted, keeps dir-b" \
    || bad "task-dirs mid-prune store_unqualified rc=$rc state=$mf_state word=$(word_status w-td-mf) $(cat "$t/err")"
  reset
  AP_ARCHIVE_WORK=$work_mf AP_ARCHIVE_PROC=$proc_mf AP_ARCHIVE_STATE=$td_state_mf \
    run prune "$mf_id" --owner-word w-td-mf --client lead-cli --agent lead-agent --session sess-mf
  local mf_out; mf_out=$(out)
  { [ "$rc" -eq 0 ] && [ "$(js "$mf_out" 'r["state"]')" = closed ] \
    && [ "$(js "$mf_out" 'r["already_absent"]')" = 1 ] && [ "$(js "$mf_out" 'r["deleted"]')" = 1 ] \
    && [ ! -e "$work_mf/dir-b/b.txt" ]; } \
    && ok "task-dirs prune: retry after mid-prune failure counts dir-a already_absent and deletes dir-b" \
    || bad "task-dirs mid-prune retry rc=$rc $mf_out $(cat "$t/err")"

  # P2 regression (r2): interrupted git prune retry counts already-absent files as already_absent, not kept_with_session
  local work_pg=$t/work-partial-git td_state_pg=$t/state-td-pg proc_pg=$t/proc-td-pg
  mkdir -p "$work_pg/partial-git/wt" "$proc_pg" "$t/git-remotes-pg"
  git init -q --bare "$t/git-remotes-pg/clean.git"
  git init -q -b main "$work_pg/partial-git/wt"
  git -C "$work_pg/partial-git/wt" config user.email t@example.com
  git -C "$work_pg/partial-git/wt" config user.name t
  git -C "$work_pg/partial-git/wt" remote add origin "$t/git-remotes-pg/clean.git"
  mk "$work_pg/partial-git/wt/a.txt" 'alpha' "$old8"
  mk "$work_pg/partial-git/wt/b.txt" 'beta' "$old8"
  git -C "$work_pg/partial-git/wt" add a.txt b.txt
  git -C "$work_pg/partial-git/wt" commit -q -m init
  git -C "$work_pg/partial-git/wt" push -q -u origin main
  find "$work_pg/partial-git" -exec touch -h -d "@$old8" {} +
  reset
  AP_ARCHIVE_WORK=$work_pg AP_ARCHIVE_PROC=$proc_pg AP_ARCHIVE_STATE=$td_state_pg AP_ARCHIVE_NOW=2026-12-11T14:40:00Z run upload task-dirs
  local pg_id; pg_id=$(js "$(out)" 'r["id"]')
  local pg_total; pg_total=$(js "$(out)" 'r["files"]')
  AP_ARCHIVE_WORK=$work_pg AP_ARCHIVE_PROC=$proc_pg AP_ARCHIVE_STATE=$td_state_pg run check-restore "$pg_id" --key-file "$key"
  [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["state"]')" = restorable ] || bad "task-dirs partial-git check-restore rc=$rc"
  local pg_paths
  pg_paths=$(python3 -I -c 'import gzip, json, sys; print("\n".join(json.loads(l)["path"] for l in gzip.decompress(open(sys.argv[1], "rb").read()).splitlines()))' "$td_state_pg/$pg_id.manifest.gz")
  { echo "$pg_paths" | grep -q 'partial-git/wt/a.txt' && echo "$pg_paths" | grep -q 'partial-git/wt/\.git/HEAD'; } \
    || bad "task-dirs partial-git manifest missing expected files"
  # Simulate interrupted prune that deleted 2 files (breaking .git so git_worktree_safe returns False on retry)
  rm -- "$work_pg/partial-git/wt/a.txt" "$work_pg/partial-git/wt/.git/HEAD"
  word w-td-pg granted deletion "ap-archive:task-dirs:$pg_id"
  reset
  AP_ARCHIVE_WORK=$work_pg AP_ARCHIVE_PROC=$proc_pg AP_ARCHIVE_STATE=$td_state_pg \
    run prune "$pg_id" --owner-word w-td-pg --client lead-cli --agent lead-agent --session sess-pg
  local pg_out pg_kept want_kept
  pg_out=$(out)
  want_kept=$(( pg_total - 2 ))
  { [ "$rc" -eq 0 ] && [ "$(js "$pg_out" 'r["state"]')" = closed ] \
    && [ "$(js "$pg_out" 'r["deleted"]')" = 0 ] \
    && [ "$(js "$pg_out" 'r["already_absent"]')" = 2 ] \
    && [ "$(js "$pg_out" 'r["kept_with_session"]')" = "$want_kept" ] \
    && [ -f "$work_pg/partial-git/wt/b.txt" ] && [ -d "$work_pg/partial-git/wt/.git" ]; } \
    && ok "task-dirs prune: interrupted git retry counts 2 absent files already_absent and $want_kept present files kept_with_session; closed" \
    || bad "task-dirs partial-git retry rc=$rc want_kept=$want_kept $pg_out $(cat "$t/err")"
  # P2 regression (r3): rmdir of an empty dir-a (0 files deleted) still counts as an effect, so dir-b guard failure exits 3
  local work_rm=$t/work-mid-rmdir td_state_rm=$t/state-td-rm proc_rm=$t/proc-td-rm
  mkdir -p "$work_rm" "$proc_rm" "$t/bin-mid-rm"
  mk "$work_rm/dir-a/a.txt" 'alpha' "$old8"
  mk "$work_rm/dir-b/b.txt" 'beta' "$old8"
  python3 -I -c 'import json, sys; json.dump({"intent": [], "hold": [], "unit": []}, open(sys.argv[1], "w"))' "$t/store.json"
  reset
  AP_ARCHIVE_WORK=$work_rm AP_ARCHIVE_PROC=$proc_rm AP_ARCHIVE_STATE=$td_state_rm AP_ARCHIVE_NOW=2026-12-11T14:45:00Z run upload task-dirs
  local rm_id; rm_id=$(js "$(out)" 'r["id"]')
  AP_ARCHIVE_WORK=$work_rm AP_ARCHIVE_PROC=$proc_rm AP_ARCHIVE_STATE=$td_state_rm run check-restore "$rm_id" --key-file "$key"
  [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["state"]')" = restorable ] || bad "task-dirs rmdir check-restore rc=$rc"
  # Remove dir-a's manifest file so dir-a is empty and remove_dirs removes dir-a with deleted=0
  rm -- "$work_rm/dir-a/a.txt"
  word w-td-rm granted deletion "ap-archive:task-dirs:$rm_id"
  cat > "$t/bin-mid-rm/ont" <<'WRAP'
#!/usr/bin/env bash
if [ ! -e "$MID_DIR_A" ]; then
  export FAKE_UNQUALIFIED=1
fi
exec "$FAKE_BIN/ont" "$@"
WRAP
  chmod +x "$t/bin-mid-rm/ont"
  reset
  PATH="$t/bin-mid-rm:$PATH" FAKE_BIN="$fake" MID_DIR_A="$work_rm/dir-a" \
    AP_ARCHIVE_WORK=$work_rm AP_ARCHIVE_PROC=$proc_rm AP_ARCHIVE_STATE=$td_state_rm \
    run prune "$rm_id" --owner-word w-td-rm --client lead-cli --agent lead-agent --session sess-rm
  PATH=$P0
  local rm_state
  rm_state=$(python3 -I -c 'import json, sys; recs = {}; [recs.__setitem__(r["id"], r) for r in (json.loads(l) for l in open(sys.argv[1]))]; print(recs[sys.argv[2]]["state"])' "$td_state_rm/log.jsonl" "$rm_id")
  { [ "$rc" -eq 3 ] && err_is store_unqualified && [ -s "$t/out" ] && [ "$(js "$(out)" 'r["state"]')" = restorable ] \
    && [ "$rm_state" = restorable ] && [ "$(word_status w-td-rm)" = granted ] \
    && [ ! -e "$work_rm/dir-a" ] && [ -f "$work_rm/dir-b/b.txt" ]; } \
    && ok "task-dirs prune: empty dir-a rmdir + dir-b store_unqualified fails exit 3 with restorable record, word granted, dir-b intact" \
    || bad "task-dirs rmdir mid-fail rc=$rc state=$rm_state word=$(word_status w-td-rm) $(cat "$t/out") $(cat "$t/err")"

  cp "$t/store.mid-saved" "$t/store.json"
}

test_prune_refuses_a_record_that_is_not_restorable
test_prune_refuses_a_word_of_another_target
test_prune_refuses_a_word_the_store_would_refuse
test_prune_keeps_a_changed_file_and_an_open_file
test_prune_keeps_a_session_whole_when_one_file_changed
test_a_session_changed_during_its_deletes_stops_and_counts
test_close_applies_the_use_once_after_a_cut_prune
test_restore_refuses_an_unsafe_member_and_compares_sha256
test_no_gpg_agent_outlives_the_verb
# spec: specs/ap/archive.md#R41
# spec: specs/ap/archive.md#R3
# spec: specs/ap/archive.md#R4
# spec: specs/ap/archive.md#R32
test_rebuildable_plan_and_prune() {
  local old4=$(( $(ep 2026-12-11T14:00:00Z) - 4 * 86400 ))
  local new1=$(( $(ep 2026-12-11T14:00:00Z) - 1 * 86400 ))
  local work_rb=$t/work-rb rb_state=$t/state-rb proc_rb=$t/proc-rb block=$t/build.lock
  mkdir -p "$work_rb" "$proc_rb" "$t/git-remotes-rb"
  cp "$t/store.json" "$t/store.rb-saved"

  # 1. Empty work_root returns count=0 and writes no record/manifest.
  python3 -I -c 'import json, sys; json.dump({"intent": [], "hold": [], "unit": []}, open(sys.argv[1], "w"))' "$t/store.json"
  reset
  AP_ARCHIVE_WORK=$work_rb AP_ARCHIVE_PROC=$proc_rb AP_ARCHIVE_STATE=$rb_state AP_BUILD_LOCK=$block \
    AP_ARCHIVE_NOW=2026-12-11T14:00:00Z run plan-rebuildable
  { [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["count"]')" = 0 ] && [ "$(js "$(out)" 'r["files"]')" = 0 ] \
    && [ ! -e "$rb_state/log.jsonl" ]; } \
    && ok "rebuildable plan: empty work_root returns count=0 and writes no record" \
    || bad "rebuildable empty plan rc=$rc $(out) $(cat "$t/err")"

  # 2. Build fixture tree covering every R41 inclusion and exclusion.
  # Helper to create a minimal git repo with a .gitignore and committed initial file.
  mk_ign_repo() {
    local rdir=$1 ign=$2
    mkdir -p "$rdir"
    git init -q -b main "$rdir"
    git -C "$rdir" config user.email t@example.com
    git -C "$rdir" config user.name t
    printf '%s\n' "$ign" > "$rdir/.gitignore"
    printf 'fn main(){}\n' > "$rdir/main.rs"
    git -C "$rdir" add .gitignore main.rs
    git -C "$rdir" commit -q -m init
  }
  # Excluded (outside of Git): target/ with handwritten file is NOT rebuildable by name alone (R41).
  mk "$work_rb/ws-nongit/target/notes.txt" 'handwritten' "$old4"
  find "$work_rb/ws-nongit" -exec touch -h -d "@$old4" {} +

  # Eligible: git-ignored target (with internal symlink + nested node_modules not double-counted), node_modules, .venv
  mk_ign_repo "$work_rb/ws-outside/wt/app" 'target/'
  mk "$work_rb/ws-outside/wt/app/target/debug/bin.o" 'obj' "$old4"
  mk "$work_rb/ws-outside/wt/app/target/sub/node_modules/pkg/index.js" 'js' "$old4"
  ln -s /etc/hostname "$work_rb/ws-outside/wt/app/target/ext-link"
  mk_ign_repo "$work_rb/ws-outside/web" 'node_modules/'
  mk "$work_rb/ws-outside/web/node_modules/a/index.js" 'nm' "$old4"
  mk_ign_repo "$work_rb/ws-outside/py" '.venv/'
  mk "$work_rb/ws-outside/py/.venv/lib/mod.py" 'py' "$old4"
  find "$work_rb/ws-outside" -exec touch -h -d "@$old4" {} +

  # Eligible: git-ignored target/ with zero tracked files
  mkdir -p "$work_rb/ws-git-ok/wt/repo"
  git init -q -b main "$work_rb/ws-git-ok/wt/repo"
  git -C "$work_rb/ws-git-ok/wt/repo" config user.email t@example.com
  git -C "$work_rb/ws-git-ok/wt/repo" config user.name t
  mk "$work_rb/ws-git-ok/wt/repo/.gitignore" 'target/' "$old4"
  mk "$work_rb/ws-git-ok/wt/repo/src/main.rs" 'fn main(){}' "$old4"
  git -C "$work_rb/ws-git-ok/wt/repo" add .gitignore src/main.rs
  git -C "$work_rb/ws-git-ok/wt/repo" commit -q -m init
  mk "$work_rb/ws-git-ok/wt/repo/target/debug/app" 'bin' "$old4"
  find "$work_rb/ws-git-ok" -exec touch -h -d "@$old4" {} +

  # Excluded: non-ignored target/ inside git repo
  mkdir -p "$work_rb/ws-git-noign/wt/repo"
  git init -q -b main "$work_rb/ws-git-noign/wt/repo"
  git -C "$work_rb/ws-git-noign/wt/repo" config user.email t@example.com
  git -C "$work_rb/ws-git-noign/wt/repo" config user.name t
  mk "$work_rb/ws-git-noign/wt/repo/src/main.rs" 'fn main(){}' "$old4"
  git -C "$work_rb/ws-git-noign/wt/repo" add src/main.rs
  git -C "$work_rb/ws-git-noign/wt/repo" commit -q -m init
  mk "$work_rb/ws-git-noign/wt/repo/target/debug/app" 'bin' "$old4"
  find "$work_rb/ws-git-noign" -exec touch -h -d "@$old4" {} +

  # Excluded: git-ignored target/ that still holds a tracked file
  mkdir -p "$work_rb/ws-git-tracked/wt/repo"
  git init -q -b main "$work_rb/ws-git-tracked/wt/repo"
  git -C "$work_rb/ws-git-tracked/wt/repo" config user.email t@example.com
  git -C "$work_rb/ws-git-tracked/wt/repo" config user.name t
  mk "$work_rb/ws-git-tracked/wt/repo/.gitignore" 'target/' "$old4"
  mk "$work_rb/ws-git-tracked/wt/repo/target/kept.txt" 'tracked' "$old4"
  git -C "$work_rb/ws-git-tracked/wt/repo" add -f target/kept.txt
  git -C "$work_rb/ws-git-tracked/wt/repo" add .gitignore
  git -C "$work_rb/ws-git-tracked/wt/repo" commit -q -m init
  find "$work_rb/ws-git-tracked" -exec touch -h -d "@$old4" {} +

  # Excluded: target/ containing .git itself, nested .git (e.g. .venv/src/pkg/.git), and orphaned worktree (.git file -> missing gitdir)
  mkdir -p "$work_rb/ws-git-inside/target/.git"
  mk "$work_rb/ws-git-inside/target/a.txt" 'x' "$old4"
  mkdir -p "$work_rb/ws-nested-git/py/.venv/src/pkg/.git"
  mk "$work_rb/ws-nested-git/py/.venv/src/pkg/mod.py" 'nested' "$old4"
  mkdir -p "$work_rb/ws-orphan-wt/wt/repo/target/debug"
  mk "$work_rb/ws-orphan-wt/wt/repo/.git" 'gitdir: /nonexistent/path/to/gitdir' "$old4"
  mk "$work_rb/ws-orphan-wt/wt/repo/target/debug/app" 'orphan' "$old4"
  find "$work_rb/ws-git-inside" "$work_rb/ws-nested-git" "$work_rb/ws-orphan-wt" -exec touch -h -d "@$old4" {} +

  # Excluded: edu-lessons, recent (<=3d), symlink target dir, open intent, active hold (unit subject + effect text), cwd busy, open fd
  mk "$work_rb/edu-lessons/wt/target/a.o" 'edu' "$old4"
  mk "$work_rb/ws-recent/wt/target/old.o" 'old' "$old4"
  mk "$work_rb/ws-recent/wt/target/new.o" 'new' "$new1"
  mkdir -p "$work_rb/ws-symlink/wt" "$t/rb-ext-target"
  mk "$t/rb-ext-target/ext.o" 'ext' "$old4"
  ln -s "$t/rb-ext-target" "$work_rb/ws-symlink/wt/target"
  mk "$work_rb/ws-open-intent/wt/target/a.o" 'oi' "$old4"
  mk "$work_rb/ws-held-unit/wt/target/a.o" 'hu' "$old4"
  mk "$work_rb/ws-effect/wt/target/a.o" 'ef' "$old4"
  mk "$work_rb/ws-cwd/wt/target/a.o" 'cwd' "$old4"
  mk "$work_rb/ws-open-fd/wt/target/a.o" 'fd' "$old4"
  # Also ensure generic word "target" in hold effect text does NOT falsely exclude unrelated ws-outside
  find "$work_rb/edu-lessons" "$work_rb/ws-open-intent" "$work_rb/ws-held-unit" "$work_rb/ws-effect" \
    "$work_rb/ws-cwd" "$work_rb/ws-open-fd" -exec touch -h -d "@$old4" {} +

  mkdir -p "$proc_rb/101" "$proc_rb/102/fd"
  ln -s "$work_rb/ws-cwd/wt/target/sub" "$proc_rb/101/cwd"
  ln -s "$work_rb/ws-open-fd/wt/target/a.o" "$proc_rb/102/fd/3"

  python3 -I -c '
import json, sys
p, w = sys.argv[1], sys.argv[2]
NS = {"instance": "vps://palantirkc", "account": "root"}
v = lambda x: {"kind": "value", "value": x}
ref = lambda ot, k: v({"object_type": ot, "namespace": NS, "native_key": k})
json.dump({
  "intent": [
    {"id": {"object_type": "intent", "namespace": NS, "native_key": "i-open"},
     "head": {"revision": "r1", "fields": {"status": v("confirmed"), "directory": v(w + "/ws-open-intent")}}},
    {"id": {"object_type": "intent", "namespace": NS, "native_key": "i-held"},
     "head": {"revision": "r1", "fields": {"status": v("met"), "directory": v(w + "/ws-held-unit")}}},
  ],
  "unit": [
    {"id": {"object_type": "unit", "namespace": NS, "native_key": "u-held"},
     "head": {"revision": "r1", "fields": {"intent": ref("intent", "i-held")}}},
  ],
  "hold": [
    {"id": {"object_type": "hold", "namespace": NS, "native_key": "h-unit"},
     "head": {"revision": "r1", "fields": {"status": v("active"), "subject": ref("unit", "u-held"), "effect": v("blocks target dir")}}},
    {"id": {"object_type": "hold", "namespace": NS, "native_key": "h-eff"},
     "head": {"revision": "r1", "fields": {"status": v("active"), "subject": ref("intent", "i-open"), "effect": v("protect ws-effect while checking target")}}},
  ],
}, open(p, "w"))' "$t/store.json" "$work_rb"

  # Store unqualified and proc unreadable refused exit 2
  reset
  FAKE_UNQUALIFIED=1 AP_ARCHIVE_WORK=$work_rb AP_ARCHIVE_PROC=$proc_rb AP_ARCHIVE_STATE=$rb_state AP_BUILD_LOCK=$block \
    AP_ARCHIVE_NOW=2026-12-11T14:00:00Z run plan-rebuildable
  { [ "$rc" -eq 2 ] && err_is store_unqualified; } \
    && ok "rebuildable plan: unqualified store refused exit 2" || bad "rebuildable unqualified rc=$rc $(cat "$t/err")"
  reset
  AP_ARCHIVE_WORK=$work_rb AP_ARCHIVE_PROC=$t/no-such-proc AP_ARCHIVE_STATE=$rb_state AP_BUILD_LOCK=$block \
    AP_ARCHIVE_NOW=2026-12-11T14:00:00Z run plan-rebuildable
  { [ "$rc" -eq 2 ] && err_is proc_unreadable; } \
    && ok "rebuildable plan: unreadable /proc refused exit 2" || bad "rebuildable proc_unreadable rc=$rc $(cat "$t/err")"

  # Real plan-rebuildable
  reset
  AP_ARCHIVE_WORK=$work_rb AP_ARCHIVE_PROC=$proc_rb AP_ARCHIVE_STATE=$rb_state AP_BUILD_LOCK=$block \
    AP_ARCHIVE_NOW=2026-12-11T14:00:00Z run plan-rebuildable
  local rb_out rb_id
  rb_out=$(out)
  rb_id=$(js "$rb_out" 'r["id"]')
  { [ "$rc" -eq 0 ] && [ "$(js "$rb_out" 'r["state"]')" = planned ] \
    && [ "$(js "$rb_out" 'r["class"]')" = rebuildable ] \
    && [ "$(js "$rb_out" 'r["count"]')" = 4 ] \
    && [ "$(js "$rb_out" 'r["files"]')" = 5 ] \
    && [ "$(js "$rb_out" 'r["links_skipped"]')" = 1 ] \
    && [ "$(js "$rb_out" 'r["unresolved_holds"]')" = '[]' ]; } \
    && ok "rebuildable plan: selects exactly 4 dirs (5 files, 1 symlink skipped), ignores generic 'target' in hold effect" \
    || bad "rebuildable plan rc=$rc $rb_out $(cat "$t/err")"

  # Upload/check-restore/restore refuse a rebuildable record id
  reset
  AP_ARCHIVE_WORK=$work_rb AP_ARCHIVE_PROC=$proc_rb AP_ARCHIVE_STATE=$rb_state run upload --verify "$rb_id"
  { [ "$rc" -eq 2 ] && err_is record_not_uploaded; } \
    && ok "rebuildable: upload --verify refused exit 2" || bad "rebuildable verify rc=$rc $(cat "$t/err")"
  reset
  AP_ARCHIVE_WORK=$work_rb AP_ARCHIVE_PROC=$proc_rb AP_ARCHIVE_STATE=$rb_state run prune "$rb_id" --owner-word w-none --client c --agent a --session s
  { [ "$rc" -eq 2 ] && err_is record_not_restorable; } \
    && ok "rebuildable: regular prune refused exit 2 record_not_restorable" || bad "rebuildable regular prune rc=$rc $(cat "$t/err")"

  # Refusals before any effect: unknown_record, wrong word target, work_root_differs, build_busy, build_lock_unavailable
  reset
  AP_ARCHIVE_WORK=$work_rb AP_ARCHIVE_PROC=$proc_rb AP_ARCHIVE_STATE=$rb_state AP_BUILD_LOCK=$block \
    run prune-rebuildable no-such-id --owner-word w-none --client c --agent a --session s
  { [ "$rc" -eq 2 ] && err_is unknown_record; } \
    && ok "rebuildable prune: unknown_record refused exit 2" || bad "rb unknown_record rc=$rc $(cat "$t/err")"
  word w-rb-bad granted deletion "ap-archive:task-dirs:$rb_id"
  reset
  AP_ARCHIVE_WORK=$work_rb AP_ARCHIVE_PROC=$proc_rb AP_ARCHIVE_STATE=$rb_state AP_BUILD_LOCK=$block \
    run prune-rebuildable "$rb_id" --owner-word w-rb-bad --client c --agent a --session s
  { [ "$rc" -eq 2 ] && err_is word_other_target && [ -f "$work_rb/ws-outside/wt/app/target/debug/bin.o" ]; } \
    && ok "rebuildable prune: wrong owner_word target refused exit 2, nothing deleted" || bad "rb wrong target rc=$rc $(cat "$t/err")"
  word w-rb granted deletion "ap-archive:rebuildable:$rb_id"
  reset
  AP_ARCHIVE_WORK=$t/other-work AP_ARCHIVE_PROC=$proc_rb AP_ARCHIVE_STATE=$rb_state AP_BUILD_LOCK=$block \
    run prune-rebuildable "$rb_id" --owner-word w-rb --client c --agent a --session s
  { [ "$rc" -eq 2 ] && err_is work_root_differs; } \
    && ok "rebuildable prune: work_root_differs refused exit 2" || bad "rb work_root_differs rc=$rc $(cat "$t/err")"

  # build_lock_unavailable (missing lock file must NOT be created per R38)
  local missing_lock=$t/does-not-exist.lock
  reset
  AP_ARCHIVE_WORK=$work_rb AP_ARCHIVE_PROC=$proc_rb AP_ARCHIVE_STATE=$rb_state AP_BUILD_LOCK=$missing_lock \
    run prune-rebuildable "$rb_id" --owner-word w-rb --client c --agent a --session s
  { [ "$rc" -eq 2 ] && err_is build_lock_unavailable && [ ! -e "$missing_lock" ] \
    && [ -f "$work_rb/ws-outside/wt/app/target/debug/bin.o" ]; } \
    && ok "rebuildable prune: missing lock file refused exit 2 build_lock_unavailable and not created (R38)" \
    || bad "rb missing lock rc=$rc exists=$(test -e "$missing_lock" && echo yes || echo no) $(cat "$t/err")"

  # build_lock_unavailable (missing parent dir)
  reset
  AP_ARCHIVE_WORK=$work_rb AP_ARCHIVE_PROC=$proc_rb AP_ARCHIVE_STATE=$rb_state AP_BUILD_LOCK=$t/missing-dir/build.lock \
    run prune-rebuildable "$rb_id" --owner-word w-rb --client c --agent a --session s
  { [ "$rc" -eq 2 ] && err_is build_lock_unavailable && [ -f "$work_rb/ws-outside/wt/app/target/debug/bin.o" ]; } \
    && ok "rebuildable prune: missing lock parent refused exit 2 build_lock_unavailable" || bad "rb lock_unavail rc=$rc $(cat "$t/err")"

  # build_busy (another process holds flock on AP_BUILD_LOCK)
  python3 -I -c '
import fcntl, os, sys, time
p, ready = sys.argv[1], sys.argv[2]
fd = os.open(p, os.O_RDWR | os.O_CREAT, 0o600)
fcntl.flock(fd, fcntl.LOCK_EX)
open(ready, "w").close()
time.sleep(10)' "$block" "$t/lock-ready" &
  local lock_pid=$!
  while [ ! -e "$t/lock-ready" ]; do sleep 0.05; done
  reset
  AP_ARCHIVE_WORK=$work_rb AP_ARCHIVE_PROC=$proc_rb AP_ARCHIVE_STATE=$rb_state AP_BUILD_LOCK=$block \
    run prune-rebuildable "$rb_id" --owner-word w-rb --client c --agent a --session s
  kill "$lock_pid" 2>/dev/null; wait "$lock_pid" 2>/dev/null || true
  rm -f "$t/lock-ready"
  { [ "$rc" -eq 2 ] && err_is build_busy && [ "$(word_status w-rb)" = granted ] \
    && [ -f "$work_rb/ws-outside/wt/app/target/debug/bin.o" ]; } \
    && ok "rebuildable prune: build_busy refused exit 2 when AP_BUILD_LOCK held, word stays granted" \
    || bad "rb build_busy rc=$rc word=$(word_status w-rb) $(cat "$t/err")"

  # Happy path prune-rebuildable
  reset
  AP_ARCHIVE_WORK=$work_rb AP_ARCHIVE_PROC=$proc_rb AP_ARCHIVE_STATE=$rb_state AP_BUILD_LOCK=$block \
    run prune-rebuildable "$rb_id" --owner-word w-rb --client lead-cli --agent lead-agent --session sess-rb
  rb_out=$(out)
  { [ "$rc" -eq 0 ] && [ "$(js "$rb_out" 'r["state"]')" = closed ] \
    && [ "$(js "$rb_out" 'r["deleted"]')" = 5 ] \
    && [ "$(word_status w-rb)" = used ] \
    && [ ! -e "$work_rb/ws-outside/wt/app/target/debug/bin.o" ] \
    && [ ! -e "$work_rb/ws-outside/wt/app/target/sub/node_modules/pkg/index.js" ] \
    && [ -L "$work_rb/ws-outside/wt/app/target/ext-link" ] \
    && [ ! -e "$work_rb/ws-outside/web/node_modules" ] \
    && [ ! -e "$work_rb/ws-outside/py/.venv" ] \
    && [ -f "$work_rb/ws-nongit/target/notes.txt" ] \
    && [ ! -e "$work_rb/ws-git-ok/wt/repo/target" ] \
    && [ -f "$work_rb/ws-git-noign/wt/repo/target/debug/app" ] \
    && [ -f "$work_rb/ws-git-tracked/wt/repo/target/kept.txt" ] \
    && [ -f "$work_rb/ws-git-inside/target/a.txt" ] \
    && [ -f "$work_rb/ws-nested-git/py/.venv/src/pkg/mod.py" ] \
    && [ -f "$work_rb/ws-orphan-wt/wt/repo/target/debug/app" ] \
    && [ -f "$work_rb/edu-lessons/wt/target/a.o" ] \
    && [ -f "$work_rb/ws-recent/wt/target/new.o" ] \
    && [ -L "$work_rb/ws-symlink/wt/target" ] \
    && [ -f "$work_rb/ws-open-intent/wt/target/a.o" ] \
    && [ -f "$work_rb/ws-held-unit/wt/target/a.o" ] \
    && [ -f "$work_rb/ws-effect/wt/target/a.o" ] \
    && [ -f "$work_rb/ws-cwd/wt/target/a.o" ] \
    && [ -f "$work_rb/ws-open-fd/wt/target/a.o" ]; } \
    && ok "rebuildable prune: deleted 5 files, removed 3 emptied dirs, left internal symlink and all excluded dirs intact; closed" \
    || bad "rb prune rc=$rc $rb_out $(cat "$t/err")"

  # Mid-prune store failure (after dir-a deleted) exits 3, leaves state=planned and word granted; retry completes and closes
  local work_rbm=$t/work-rb-mid rb_state_m=$t/state-rb-mid proc_rbm=$t/proc-rb-mid
  mkdir -p "$work_rbm" "$proc_rbm" "$t/bin-rb-mid"
  mk_ign_repo "$work_rbm/ws-a" 'target/'
  mk_ign_repo "$work_rbm/ws-b" 'target/'
  mk "$work_rbm/ws-a/target/a.o" 'aaa' "$old4"
  mk "$work_rbm/ws-b/target/b.o" 'bbb' "$old4"
  python3 -I -c 'import json, sys; json.dump({"intent": [], "hold": [], "unit": []}, open(sys.argv[1], "w"))' "$t/store.json"
  reset
  AP_ARCHIVE_WORK=$work_rbm AP_ARCHIVE_PROC=$proc_rbm AP_ARCHIVE_STATE=$rb_state_m AP_BUILD_LOCK=$block \
    AP_ARCHIVE_NOW=2026-12-11T14:10:00Z run plan-rebuildable
  local rbm_id; rbm_id=$(js "$(out)" 'r["id"]')
  word w-rbm granted deletion "ap-archive:rebuildable:$rbm_id"
  cat > "$t/bin-rb-mid/ont" <<'WRAP'
#!/usr/bin/env bash
if [ ! -e "$MID_A" ]; then
  export FAKE_UNQUALIFIED=1
fi
exec "$FAKE_BIN/ont" "$@"
WRAP
  chmod +x "$t/bin-rb-mid/ont"
  local P0=$PATH
  reset
  PATH="$t/bin-rb-mid:$PATH" FAKE_BIN="$fake" MID_A="$work_rbm/ws-a/target/a.o" \
    AP_ARCHIVE_WORK=$work_rbm AP_ARCHIVE_PROC=$proc_rbm AP_ARCHIVE_STATE=$rb_state_m AP_BUILD_LOCK=$block \
    run prune-rebuildable "$rbm_id" --owner-word w-rbm --client lead-cli --agent lead-agent --session sess-rbm
  PATH=$P0
  local rbm_state
  rbm_state=$(python3 -I -c 'import json, sys; recs = {}; [recs.__setitem__(r["id"], r) for r in (json.loads(l) for l in open(sys.argv[1]))]; print(recs[sys.argv[2]]["state"])' "$rb_state_m/log.jsonl" "$rbm_id")
  { [ "$rc" -eq 3 ] && err_is store_unqualified && [ "$rbm_state" = planned ] \
    && [ "$(word_status w-rbm)" = granted ] && [ ! -e "$work_rbm/ws-a/target/a.o" ] && [ -f "$work_rbm/ws-b/target/b.o" ]; } \
    && ok "rebuildable prune: mid-prune store_unqualified exits 3, leaves state=planned and word granted, keeps ws-b" \
    || bad "rb mid-fail rc=$rc state=$rbm_state word=$(word_status w-rbm) $(cat "$t/err")"
  reset
  AP_ARCHIVE_WORK=$work_rbm AP_ARCHIVE_PROC=$proc_rbm AP_ARCHIVE_STATE=$rb_state_m AP_BUILD_LOCK=$block \
    run prune-rebuildable "$rbm_id" --owner-word w-rbm --client lead-cli --agent lead-agent --session sess-rbm
  local rbm_out; rbm_out=$(out)
  { [ "$rc" -eq 0 ] && [ "$(js "$rbm_out" 'r["state"]')" = closed ] \
    && [ "$(js "$rbm_out" 'r["already_absent"]')" = 1 ] && [ "$(js "$rbm_out" 'r["deleted"]')" = 1 ] \
    && [ ! -e "$work_rbm/ws-b/target" ]; } \
    && ok "rebuildable prune: retry after mid-prune failure counts ws-a already_absent and deletes ws-b" \
    || bad "rb mid-retry rc=$rc $rbm_out $(cat "$t/err")"

  # Nested .git added between plan-rebuildable and prune-rebuildable protects the whole dir
  local work_rbn=$t/work-rb-nested rb_state_n=$t/state-rb-nested proc_rbn=$t/proc-rb-nested
  mkdir -p "$work_rbn" "$proc_rbn"
  mk_ign_repo "$work_rbn/ws-n/py" '.venv/'
  mk "$work_rbn/ws-n/py/.venv/src/pkg/mod.py" 'mod' "$old4"
  find "$work_rbn" -exec touch -h -d "@$old4" {} +
  python3 -I -c 'import json, sys; json.dump({"intent": [], "hold": [], "unit": []}, open(sys.argv[1], "w"))' "$t/store.json"
  reset
  AP_ARCHIVE_WORK=$work_rbn AP_ARCHIVE_PROC=$proc_rbn AP_ARCHIVE_STATE=$rb_state_n AP_BUILD_LOCK=$block \
    AP_ARCHIVE_NOW=2026-12-11T14:15:00Z run plan-rebuildable
  local rbn_id; rbn_id=$(js "$(out)" 'r["id"]')
  mkdir -p "$work_rbn/ws-n/py/.venv/src/pkg/.git"
  word w-rbn granted deletion "ap-archive:rebuildable:$rbn_id"
  reset
  AP_ARCHIVE_WORK=$work_rbn AP_ARCHIVE_PROC=$proc_rbn AP_ARCHIVE_STATE=$rb_state_n AP_BUILD_LOCK=$block \
    run prune-rebuildable "$rbn_id" --owner-word w-rbn --client lead-cli --agent lead-agent --session sess-rbn
  { [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["deleted"]')" = 0 ] && [ "$(js "$(out)" 'r["kept_protected"]')" = 1 ] \
    && [ -f "$work_rbn/ws-n/py/.venv/src/pkg/mod.py" ]; } \
    && ok "rebuildable prune: nested .git added after plan protects the whole directory (0 deleted, kept_protected=1)" \
    || bad "rb nested-git recheck rc=$rc $(out) $(cat "$t/err")"

  # Executable behavioral tests for scripts/ap-disk-archive-hook and deploy/ap-disk-series.service
  local repo_root hook_script svc_file hdir
  repo_root=$(cd "$(dirname "$tool")/.." && pwd -P)
  hook_script=$repo_root/scripts/ap-disk-archive-hook
  svc_file=$repo_root/deploy/ap-disk-series.service
  hdir=$t/hook-test
  mkdir -p "$hdir/state"
  grep -q '^ExecStartPost=-/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-disk-archive-hook$' "$svc_file" \
    && ok "ap-disk-series.service: ExecStartPost=- invokes scripts/ap-disk-archive-hook" \
    || bad "ap-disk-series.service missing expected ExecStartPost=-"

  cat > "$hdir/stub-ap-archive" <<'STUB'
#!/usr/bin/env python3
import json, os, signal, sys, time
hdir = os.path.dirname(os.path.abspath(__file__))
cfg = json.load(open(os.path.join(hdir, "stub-cfg.json")))
log = cfg["log"]
args = sys.argv[1:]
with open(log, "a") as f:
    f.write(" ".join(args) + "\n")
if args[0] == "plan":
    cls = args[1]
    if cfg.get("hang_class") == cls:
        def _term(_s, _f):
            open(cfg["term_marker"], "w").write(cls)
            sys.exit(143)
        signal.signal(signal.SIGTERM, _term)
        time.sleep(30)
    b = int(cfg.get("plan_bytes", {}).get(cls, 0))
    print(json.dumps({"class": cls, "bytes": b}))
    sys.exit(0)
if args[0] == "upload" and len(args) == 2:
    cls = args[1]
    state_log = os.path.join(cfg["state"], "log.jsonl")
    rec = {"id": f"{cls}-rec-1", "class": cls, "state": cfg.get("upload_state", "verified")}
    with open(state_log, "a") as f:
        f.write(json.dumps(rec) + "\n")
    print(json.dumps(rec))
    sys.exit(0)
if args[0] == "upload" and args[1] == "--verify":
    print(json.dumps({"id": args[2], "state": "verified"}))
    sys.exit(0)
sys.exit(2)
STUB
  chmod +x "$hdir/stub-ap-archive"

  # Hook case A: non-gdrive-lifecycle remote is a strict no-op
  printf '{"remote":"gdrive-ultra:00-system"}\n' > "$hdir/cfg-ultra.json"
  printf '{"log":"%s/calls.log","state":"%s/state","plan_bytes":{"session-records":2000000000}}\n' "$hdir" "$hdir" > "$hdir/stub-cfg.json"
  : > "$hdir/calls.log"
  python3 -I -B "$hook_script" --config "$hdir/cfg-ultra.json" --state "$hdir/state" --ap-archive "$hdir/stub-ap-archive" --free-bytes 1000000 > "$hdir/out"
  [ ! -s "$hdir/calls.log" ] \
    && ok "hook: non-gdrive-lifecycle remote is a strict no-op (0 calls)" \
    || bad "hook ultra remote called: $(cat "$hdir/calls.log")"

  # Hook case B: free >= 30 GiB and reclaimable < 1 GiB skips upload
  printf '{"remote":"gdrive-lifecycle:00-system"}\n' > "$hdir/cfg-lc.json"
  printf '{"log":"%s/calls.log","state":"%s/state","plan_bytes":{"session-records":1000,"task-dirs":1000}}\n' "$hdir" "$hdir" > "$hdir/stub-cfg.json"
  : > "$hdir/calls.log"
  python3 -I -B "$hook_script" --config "$hdir/cfg-lc.json" --state "$hdir/state" --ap-archive "$hdir/stub-ap-archive" --free-bytes $(( 35 * 1024 * 1024 * 1024 )) > "$hdir/out"
  { grep -q '^plan session-records$' "$hdir/calls.log" && grep -q '^plan task-dirs$' "$hdir/calls.log" \
    && ! grep -q '^upload ' "$hdir/calls.log"; } \
    && ok "hook: free >= 30 GiB and reclaimable < 1 GiB plans only (0 uploads)" \
    || bad "hook threshold skip failed: $(cat "$hdir/calls.log")"

  # Hook case C: run hook TWICE with free < 30 GiB; assert EXACTLY 1 upload per class (no duplicate daily upload!)
  : > "$hdir/calls.log"; : > "$hdir/state/log.jsonl"
  printf '{"log":"%s/calls.log","state":"%s/state","plan_bytes":{"session-records":500,"task-dirs":500},"upload_state":"verified"}\n' "$hdir" "$hdir" > "$hdir/stub-cfg.json"
  python3 -I -B "$hook_script" --config "$hdir/cfg-lc.json" --state "$hdir/state" --ap-archive "$hdir/stub-ap-archive" --free-bytes $(( 20 * 1024 * 1024 * 1024 )) > "$hdir/out"
  python3 -I -B "$hook_script" --config "$hdir/cfg-lc.json" --state "$hdir/state" --ap-archive "$hdir/stub-ap-archive" --free-bytes $(( 20 * 1024 * 1024 * 1024 )) > "$hdir/out2"
  # Hook case C (Wave 19A): running twice with free < 30 GiB uses 20h cadence floor so recent verified records aren't re-uploaded.
  local hnow; hnow=$(date -u +%Y%m%dT%H%M%SZ)
  local up_sr up_td
  printf '{"id":"session-records-older-7d-%s-11111111","class":"session-records","state":"verified","sha256":"%s"}\n' "$hnow" "$(printf '{"path":"x"}\n' | sha256sum | cut -d' ' -f1)" > "$hdir/state/log.jsonl"
  printf '{"id":"task-dirs-older-7d-%s-22222222","class":"task-dirs","state":"verified","sha256":"%s"}\n' "$hnow" "$(printf '{"path":"y"}\n' | sha256sum | cut -d' ' -f1)" >> "$hdir/state/log.jsonl"
  printf '{"path":"x"}\n' | gzip > "$hdir/state/session-records-older-7d-${hnow}-11111111.manifest.gz"
  printf '{"path":"y"}\n' | gzip > "$hdir/state/task-dirs-older-7d-${hnow}-22222222.manifest.gz"
  : > "$hdir/calls.log"
  python3 -I -B "$hook_script" --config "$hdir/cfg-lc.json" --state "$hdir/state" --ap-archive "$hdir/stub-ap-archive" --free-bytes $(( 10 * 1024 * 1024 * 1024 )) > "$hdir/out"
  up_sr=$(grep -c '^upload session-records$' "$hdir/calls.log" || true)
  up_td=$(grep -c '^upload task-dirs$' "$hdir/calls.log" || true)
  { [ "$up_sr" = 0 ] && [ "$up_td" = 0 ] && grep -q '"skipped_cadence":\["session-records","task-dirs"\]' "$hdir/state/hook-last.json"; } \
    && ok "hook: 20h cadence floor prevents same-day re-upload of verified records (Wave 19A)" \
    || bad "hook duplicate upload check failed: up_sr=$up_sr up_td=$up_td calls=$(cat "$hdir/calls.log") out=$(cat "$hdir/state/hook-last.json")"

  # Hook case D (Wave 19A): uploaded record triggers --verify and skips new upload; restorable record does NOT stall task-dirs
  : > "$hdir/calls.log"
  printf '{"id":"sr-up","class":"session-records","state":"uploaded"}\n{"id":"td-res","class":"task-dirs","state":"restorable"}\n' > "$hdir/state/log.jsonl"
  printf '{"log":"%s/calls.log","state":"%s/state","plan_bytes":{"session-records":2000000000,"task-dirs":2000000000}}\n' "$hdir" "$hdir" > "$hdir/stub-cfg.json"
  python3 -I -B "$hook_script" --config "$hdir/cfg-lc.json" --state "$hdir/state" --ap-archive "$hdir/stub-ap-archive" --free-bytes $(( 10 * 1024 * 1024 * 1024 )) > "$hdir/out"
  { grep -q '^upload --verify sr-up$' "$hdir/calls.log" \
    && ! grep -q '^upload session-records$' "$hdir/calls.log" \
    && grep -q '^upload task-dirs$' "$hdir/calls.log"; } \
    && ok "hook: uploaded record runs --verify and skips upload; restorable record no longer stalls task-dirs (Wave 19A)" \
    || bad "hook pending state check failed: $(cat "$hdir/calls.log")"

  # Hook case E: timeout sends SIGTERM (not SIGKILL) and continues to the next class
  : > "$hdir/calls.log"; : > "$hdir/state/log.jsonl"; rm -f "$hdir/term-marker"
  printf '{"log":"%s/calls.log","state":"%s/state","hang_class":"session-records","term_marker":"%s/term-marker","plan_bytes":{"task-dirs":2000000000}}\n' "$hdir" "$hdir" "$hdir" > "$hdir/stub-cfg.json"
  python3 -I -B "$hook_script" --config "$hdir/cfg-lc.json" --state "$hdir/state" --ap-archive "$hdir/stub-ap-archive" \
      --free-bytes $(( 40 * 1024 * 1024 * 1024 )) --plan-timeout 0.4 --term-grace 2.0 > "$hdir/out"
  { [ "$(cat "$hdir/term-marker" 2>/dev/null)" = session-records ] \
    && grep -q '^plan task-dirs$' "$hdir/calls.log" && grep -q '^upload task-dirs$' "$hdir/calls.log"; } \
    && ok "hook: timeout sends SIGTERM to session-records and still plans/uploads task-dirs (>= 1 GiB)" \
    || bad "hook SIGTERM/continue check failed: marker=$(cat "$hdir/term-marker" 2>/dev/null) calls=$(cat "$hdir/calls.log")"

  cp "$t/store.rb-saved" "$t/store.json"
}

test_rebuildable_proc_scan_is_batched_and_lock_released() {
  local old4=$(( $(date -u -d 2026-12-11T14:20:00Z +%s) - 4 * 86400 ))
  local block=$t/batch-build.lock
  : > "$block"
  local wt_dir=$t/work-rb-batch st_dir=$t/state-rb-batch pr_dir=$t/proc-rb-batch
  mkdir -p "$wt_dir/ws-big/wt/node_modules" "$pr_dir"
  git init -q -b main "$wt_dir/ws-big/wt"
  git -C "$wt_dir/ws-big/wt" config user.email t@example.com
  git -C "$wt_dir/ws-big/wt" config user.name t
  printf 'node_modules/\n' > "$wt_dir/ws-big/wt/.gitignore"
  git -C "$wt_dir/ws-big/wt" add .gitignore
  git -C "$wt_dir/ws-big/wt" commit -q -m init
  local i
  for i in $(seq 1 40); do
    printf 'x' > "$wt_dir/ws-big/wt/node_modules/f${i}.js"
    touch -h -d "@$old4" "$wt_dir/ws-big/wt/node_modules/f${i}.js"
  done
  find "$wt_dir" -exec touch -h -d "@$old4" {} +
  python3 -I -c 'import json, sys; json.dump({"intent": [], "hold": [], "unit": []}, open(sys.argv[1], "w"))' "$t/store.json"
  reset
  AP_ARCHIVE_WORK=$wt_dir AP_ARCHIVE_PROC=$pr_dir AP_ARCHIVE_STATE=$st_dir AP_BUILD_LOCK=$block \
    AP_ARCHIVE_NOW=2026-12-11T14:20:00Z run plan-rebuildable
  local rid; rid=$(js "$(out)" 'r["id"]')
  word w-rbb granted deletion "ap-archive:rebuildable:$rid"
  local count_log=$t/proc-scan-count.txt
  python3 -I -c '
import importlib.machinery, importlib.util, json, os, sys
tool, wt, st, pr, blk, rid, clog = sys.argv[1:8]
os.environ.update({"AP_ARCHIVE_WORK": wt, "AP_ARCHIVE_STATE": st, "AP_ARCHIVE_PROC": pr, "AP_BUILD_LOCK": blk})
loader = importlib.machinery.SourceFileLoader("ap_archive", tool)
spec = importlib.util.spec_from_loader("ap_archive", loader)
mod = importlib.util.module_from_spec(spec)
loader.exec_module(mod)
calls = [0]
lock_held_at_unlink = [False]
orig_open = mod.open_inodes
orig_probe = mod.probe
def counted_open():
    calls[0] += 1
    return orig_open()
def checked_probe(row, held, delete=False):
    if delete:
        import fcntl
        fd = os.open(blk, os.O_RDWR)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            fcntl.flock(fd, fcntl.LOCK_UN)
        except BlockingIOError:
            lock_held_at_unlink[0] = True
        finally:
            os.close(fd)
    return orig_probe(row, held, delete=delete)
mod.open_inodes = counted_open
mod.probe = checked_probe
res = mod.do_prune_rebuildable(rid, {"--owner-word": "w-rbb", "--client": "c", "--agent": "a", "--session": "s"})
with open(clog, "w") as f:
    json.dump({"calls": calls[0], "lock_held_at_unlink": lock_held_at_unlink[0], "deleted": res["deleted"], "state": res["state"]}, f)
' "$tool" "$wt_dir" "$st_dir" "$pr_dir" "$block" "$rid" "$count_log"
  local ok_res
  ok_res=$(python3 -I -c 'import json, sys; d = json.load(open(sys.argv[1])); print(int(d["calls"] <= 3 and not d["lock_held_at_unlink"] and d["deleted"] == 40 and d["state"] == "closed"))' "$count_log")
  [ "$ok_res" = 1 ] \
    && ok "rebuildable prune: 40 files scanned with <=3 open_inodes() calls and build.lock released before unlink" \
    || bad "rebuildable batch check failed: $(cat "$count_log")"
}

test_w5_rclone_config_hook_and_cold_classes() {
  local w5=$t/w5
  mkdir -p "$w5/state" "$w5/proc" "$w5/evals/intake/old-run" "$w5/evals/intake/gate-mol-base" "$w5/evals/intake/new-run" \
    "$w5/units/_base" "$w5/units/u-merged-old" "$w5/units/u-draft-old" "$w5/units/u-unlisted-old" "$w5/units/u-merged-new" \
    "$w5/corpus/cur-rel" "$w5/corpus/prev-rel" "$w5/corpus/old-rel" \
    "$w5/arch/work-20261101" "$w5/arch/work-20261210" "$w5/arch/manifests-20261101" \
    "$w5/pg" \
    "$w5/agy/acct-a/.gemini/antigravity-cli/brain/11111111-1111-1111-1111-111111111111" \
    "$w5/agy/acct-a/.gemini/antigravity-cli/brain/22222222-2222-2222-2222-222222222222" \
    "$w5/agy/acct-a/.gemini/antigravity-cli/brain/33333333-3333-3333-3333-333333333333" \
    "$w5/agy/acct-a/.gemini/antigravity-cli/conversations"
  printf 'old' > "$w5/evals/intake/old-run/a.json"
  printf 'mol' > "$w5/evals/intake/gate-mol-base/a.json"
  printf 'new' > "$w5/evals/intake/new-run/a.json"
  printf 'base' > "$w5/units/_base/a.txt"
  printf 'merged' > "$w5/units/u-merged-old/a.txt"
  printf 'draft' > "$w5/units/u-draft-old/a.txt"
  printf 'unlist' > "$w5/units/u-unlisted-old/a.txt"
  printf 'mnew' > "$w5/units/u-merged-new/a.txt"
  printf '{"release_id":"cur-rel","previous":"prev-rel"}' > "$w5/corpus/current.json"
  printf 'cur' > "$w5/corpus/cur-rel/idx"
  printf 'prev' > "$w5/corpus/prev-rel/idx"
  printf 'old' > "$w5/corpus/old-rel/idx"
  printf 'aw' > "$w5/arch/work-20261101/f"
  printf 'an' > "$w5/arch/work-20261210/f"
  printf 'am' > "$w5/arch/manifests-20261101/m"
  printf 'INDEX' > "$w5/arch/INDEX.md"
  printf 'd1' > "$w5/pg/ap-pg-20261201T034000Z.dump"
  printf 'd2' > "$w5/pg/ap-pg-20261202T034000Z.dump"
  printf 'd3' > "$w5/pg/ap-pg-20261203T034000Z.dump"
  printf 'hot' > "$w5/pg/ap-pg-hot-20261201T034500Z.dump"
  printf 'part' > "$w5/pg/ap-pg-20261201T034000Z.dump.partial.1"
  printf 's1' > "$w5/agy/acct-a/.gemini/antigravity-cli/brain/11111111-1111-1111-1111-111111111111/log.txt"
  printf 's1c' > "$w5/agy/acct-a/.gemini/antigravity-cli/conversations/11111111-1111-1111-1111-111111111111.pb"
  printf 's2' > "$w5/agy/acct-a/.gemini/antigravity-cli/brain/22222222-2222-2222-2222-222222222222/log.txt"
  printf 's3' > "$w5/agy/acct-a/.gemini/antigravity-cli/brain/33333333-3333-3333-3333-333333333333/log.txt"
  printf 'tok' > "$w5/agy/acct-a/.gemini/antigravity-cli/antigravity-oauth-token"
  mkdir -p "$w5/proc/999/fd"
  printf 'agy --session 22222222-2222-2222-2222-222222222222\0' > "$w5/proc/999/cmdline"

  # Cold-offload extra coverage: non-UUID AGY entry, symlink inside evals dir, cwd exclusion, lock files.
  mkdir -p "$w5/agy/acct-a/.gemini/antigravity-cli/brain/not-a-uuid"
  printf 'x' > "$w5/agy/acct-a/.gemini/antigravity-cli/brain/not-a-uuid/f"
  ln -s "$w5/evals/intake/new-run/a.json" "$w5/evals/intake/old-run/link.json"
  mkdir -p "$w5/evals/intake/cwd-old"
  printf 'cw' > "$w5/evals/intake/cwd-old/a.json"
  mkdir -p "$w5/proc/998/fd"
  ln -s "$w5/evals/intake/cwd-old" "$w5/proc/998/cwd"
  touch "$w5/pg/.dump-hot.lock" "$w5/corpus/.build.lock"

  # Set deterministic mtimes (old = 2026-11-25, new = 2026-12-10; AP_ARCHIVE_NOW = 2026-12-15T00:00:00Z).
  python3 -I -c '
import os, sys
w5 = sys.argv[1]
old_ts = 1795564800  # 2026-11-25T00:00:00Z
new_ts = 1796860800  # 2026-12-10T00:00:00Z
d1_ts, d2_ts, d3_ts = 1796096400, 1796182800, 1796269200
for p in [
    "evals/intake/old-run/a.json", "evals/intake/old-run",
    "evals/intake/cwd-old/a.json", "evals/intake/cwd-old",
    "evals/intake/gate-mol-base/a.json", "evals/intake/gate-mol-base",
    "units/_base/a.txt", "units/_base",
    "units/u-merged-old/a.txt", "units/u-merged-old",
    "units/u-draft-old/a.txt", "units/u-draft-old",
    "units/u-unlisted-old/a.txt", "units/u-unlisted-old",
    "corpus/old-rel/idx", "corpus/old-rel",
    "arch/work-20261101/f", "arch/work-20261101",
    "arch/manifests-20261101/m", "arch/manifests-20261101",
    "arch/INDEX.md",
    "pg/ap-pg-hot-20261201T034500Z.dump",
    "pg/ap-pg-20261201T034000Z.dump.partial.1",
    "agy/acct-a/.gemini/antigravity-cli/brain/11111111-1111-1111-1111-111111111111/log.txt",
    "agy/acct-a/.gemini/antigravity-cli/brain/11111111-1111-1111-1111-111111111111",
    "agy/acct-a/.gemini/antigravity-cli/conversations/11111111-1111-1111-1111-111111111111.pb",
    "agy/acct-a/.gemini/antigravity-cli/brain/22222222-2222-2222-2222-222222222222/log.txt",
    "agy/acct-a/.gemini/antigravity-cli/brain/22222222-2222-2222-2222-222222222222",
    "agy/acct-a/.gemini/antigravity-cli/brain/not-a-uuid/f",
    "agy/acct-a/.gemini/antigravity-cli/brain/not-a-uuid",
    "agy/acct-a/.gemini/antigravity-cli/antigravity-oauth-token",
]:
    os.utime(os.path.join(w5, p), (old_ts, old_ts))
for p in [
    "evals/intake/new-run/a.json", "evals/intake/new-run",
    "units/u-merged-new/a.txt", "units/u-merged-new",
    "arch/work-20261210/f", "arch/work-20261210",
    "agy/acct-a/.gemini/antigravity-cli/brain/33333333-3333-3333-3333-333333333333/log.txt",
    "agy/acct-a/.gemini/antigravity-cli/brain/33333333-3333-3333-3333-333333333333",
]:
    os.utime(os.path.join(w5, p), (new_ts, new_ts))
os.utime(os.path.join(w5, "pg/ap-pg-20261201T034000Z.dump"), (d1_ts, d1_ts))
os.utime(os.path.join(w5, "pg/ap-pg-20261202T034000Z.dump"), (d2_ts, d2_ts))
os.utime(os.path.join(w5, "pg/ap-pg-20261203T034000Z.dump"), (d3_ts, d3_ts))
' "$w5"

  # 1. Test RCLONE_CONFIG precedence (incl. relative path ignored) + cold-offload filters + M1 ordering + prune guard.
  python3 -I -c '
import datetime, fcntl, gzip, hashlib, importlib.machinery, importlib.util, json, os, sys
tool, w5 = sys.argv[1], sys.argv[2]
loader = importlib.machinery.SourceFileLoader("ap_archive_w5", tool)
spec = importlib.util.spec_from_loader("ap_archive_w5", loader)
mod = importlib.util.module_from_spec(spec)
loader.exec_module(mod)

# RCLONE_CONFIG precedence: AP_RCLONE_CONFIG > RCLONE_CONFIG; relative paths ignored.
os.environ["RCLONE_CONFIG"] = "/tmp/env-rclone.conf"
os.environ["AP_RCLONE_CONFIG"] = "relative/rclone.conf"
assert mod.resolve_rclone_config() == "/tmp/env-rclone.conf"
os.environ["AP_RCLONE_CONFIG"] = "/tmp/ap-rclone.conf"
assert mod.resolve_rclone_config() == "/tmp/ap-rclone.conf"
assert mod.rclone_env()["RCLONE_CONFIG"] == "/tmp/ap-rclone.conf"

# Override roots and stub ont_search_all for units-closed-gt7d.
os.environ["AP_ARCHIVE_EVALS"] = os.path.join(w5, "evals")
os.environ["AP_ARCHIVE_UNITS"] = os.path.join(w5, "units")
os.environ["AP_ARCHIVE_CORPUS_RELEASES"] = os.path.join(w5, "corpus")
os.environ["AP_ARCHIVE_ARCHIVE_ROOT"] = os.path.join(w5, "arch")
os.environ["AP_ARCHIVE_PG_DUMPS"] = os.path.join(w5, "pg")
os.environ["AP_ARCHIVE_AGY_ACCOUNTS"] = os.path.join(w5, "agy")
os.environ["AP_ARCHIVE_PROC"] = os.path.join(w5, "proc")
mod.ont_search_all = lambda ot: [
    {"id": {"native_key": "u-merged-old"}, "head": {"fields": {"state": {"kind": "value", "value": "merged"}}}},
    {"id": {"native_key": "u-draft-old"}, "head": {"fields": {"state": {"kind": "value", "value": "draft"}}}},
    {"id": {"native_key": "u-merged-new"}, "head": {"fields": {"state": {"kind": "value", "value": "merged"}}}},
] if ot == "unit" else []

now = datetime.datetime(2026, 12, 15, 0, 0, 0, tzinfo=datetime.timezone.utc)
ep = mod.do_plan("evals-gt7d", now)
assert ep["files"] == 1 and ep["bytes"] == 3 and ep["links_skipped"] == 1, ep  # excludes gate-mol, new, cwd-old; skips symlink
assert mod.do_plan("units-closed-gt7d", now)["files"] == 1
assert mod.do_plan("units-closed-gt7d", now)["bytes"] == 6  # u-merged-old/a.txt only
assert mod.do_plan("corpus-releases-old", now)["files"] == 1
assert mod.do_plan("corpus-releases-old", now)["bytes"] == 3  # old-rel/idx only
assert mod.do_plan("archive-cold", now)["files"] == 1
assert mod.do_plan("archive-cold", now)["bytes"] == 2  # work-20261101/f only
assert mod.do_plan("pg-dumps-old", now)["files"] == 1
assert mod.do_plan("pg-dumps-old", now)["bytes"] == 2  # d1 only (keeps d2, d3, excludes hot & partial)
assert mod.do_plan("agy-sessions", now)["files"] == 2
assert mod.do_plan("agy-sessions", now)["bytes"] == 5  # UUID 1111... only (excludes active 2222, new 3333, not-a-uuid, token)

# Corpus lock held -> corpus_busy; missing current.json -> corpus_current_unreadable.
cfd = os.open(os.path.join(w5, "corpus", ".build.lock"), os.O_RDWR)
fcntl.flock(cfd, fcntl.LOCK_EX | fcntl.LOCK_NB)
try:
    mod.do_plan("corpus-releases-old", now)
    raise AssertionError("expected corpus_busy")
except mod.Stop as s:
    assert s.exit_code == 2 and s.code == "corpus_busy", (s.exit_code, s.code)
finally:
    os.close(cfd)

os.remove(os.path.join(w5, "corpus", "current.json"))
try:
    mod.do_plan("corpus-releases-old", now)
    raise AssertionError("expected corpus_current_unreadable")
except mod.Stop as s:
    assert s.exit_code == 2 and s.code == "corpus_current_unreadable", (s.exit_code, s.code)

# Unreadable /proc fails closed with proc_unreadable.
os.environ["AP_ARCHIVE_PROC"] = os.path.join(w5, "no-such-proc")
try:
    mod.do_plan("agy-sessions", now)
    raise AssertionError("expected proc_unreadable")
except mod.Stop as s:
    assert s.exit_code == 2 and s.code == "proc_unreadable", (s.exit_code, s.code)
os.environ["AP_ARCHIVE_PROC"] = os.path.join(w5, "proc")

# M1: do_upload refuses dump_busy BEFORE listing or appending abandoned line to log.jsonl!
st_dir = os.path.join(w5, "m1-state")
os.makedirs(st_dir, exist_ok=True)
rec_path = os.path.join(w5, "recip.asc")
with open(rec_path, "wb") as f:
    f.write(b"FAKE-RECIPIENT")
cfg_path = os.path.join(w5, "m1-backup.json")
with open(cfg_path, "w") as f:
    json.dump({"recipient": rec_path, "remote": "gdrive-lifecycle:enc"}, f)
log_path = os.path.join(st_dir, "log.jsonl")
uploading_rec = {"id": "pg-dumps-old-older-2d-20261214T000000Z-deadbeef", "class": "pg-dumps-old", "state": "uploading"}
with open(log_path, "w") as f:
    f.write(json.dumps(uploading_rec) + "\n")
os.environ["AP_BACKUP_CONFIG"] = cfg_path
os.environ["AP_ARCHIVE_STATE"] = st_dir
pfd = os.open(os.path.join(w5, "pg", ".dump-daily.lock"), os.O_CREAT | os.O_RDWR, 0o600)
fcntl.flock(pfd, fcntl.LOCK_EX | fcntl.LOCK_NB)
list_called = []
mod.list_remote = lambda *a, **k: list_called.append(1) or []
try:
    mod.do_upload("pg-dumps-old", now)
    raise AssertionError("expected dump_busy")
except mod.Stop as s:
    assert s.exit_code == 2 and s.code == "dump_busy", (s.exit_code, s.code)
finally:
    os.close(pfd)
assert not list_called, "list_remote must not be called before refusal"
assert open(log_path).read().count("abandoned") == 0, "abandoned must not be written before refusal"

# S2: actual do_prune on a restorable cold-offload record refuses upload_only_class with 0 ont calls!
s2_dir = os.path.join(w5, "s2-state")
os.makedirs(s2_dir, exist_ok=True)
os.environ["AP_ARCHIVE_STATE"] = s2_dir
cold_id = "evals-gt7d-older-7d-20261214T000000Z-12345678"
man = b""
sha = hashlib.sha256(man).hexdigest()
with gzip.open(os.path.join(s2_dir, f"{cold_id}.manifest.gz"), "wb") as gz:
    gz.write(man)
with open(os.path.join(s2_dir, "log.jsonl"), "a") as f:
    f.write(json.dumps({"id": cold_id, "class": "evals-gt7d", "state": "restorable", "sha256": sha}) + "\n")
ont_called = []
mod.ont_read = lambda *a, **k: ont_called.append(1)
try:
    mod.do_prune(cold_id, {"--owner-word": "w", "--client": "c", "--agent": "a", "--session": "s"})
    raise AssertionError("expected upload_only_class")
except mod.Stop as s:
    assert s.exit_code == 2 and s.code == "upload_only_class", (s.exit_code, s.code)
assert not ont_called, "ont must not be called for upload_only_class"
' "$tool" "$w5" && ok "w5: RCLONE_CONFIG, 6 cold filters, M1 pre-listing refusal, locks, proc fail-closed, real prune guard pass" || bad "w5 cold class test failed"

  # 2. Test ap-disk-archive-hook bounded JSON error_code capture (rejects invalid codes, handles timeout, never leaks).
  local hook="${tool%/*}/ap-disk-archive-hook"
  cat > "$w5/fake-ap-archive" <<'FHOOK'
#!/usr/bin/env python3
import sys, time
if sys.argv[1] == "plan":
    cls = sys.argv[2]
    print("SENSITIVE_RAW_STDERR_SHOULD_NEVER_LEAK", file=sys.stderr)
    if cls == "pg-dumps-old":
        print('{"error":{"code":"Bearer secret"}}', file=sys.stderr)
        sys.exit(2)
    if cls == "agy-sessions":
        time.sleep(5)
    print('{"error":{"code":"store_unqualified"}}', file=sys.stderr)
    sys.exit(2)
sys.exit(0)
FHOOK
  chmod +x "$w5/fake-ap-archive"
  printf '{"remote":"gdrive-lifecycle:enc"}' > "$w5/backup.json"
  local h_out
  h_out=$(python3 -I -B "$hook" --config "$w5/backup.json" --state "$w5/state" --ap-archive "$w5/fake-ap-archive" --free-bytes 1000000 --plan-timeout 0.2 --term-grace 0.2)
  python3 -I -c '
import json, sys
raw = sys.argv[1]
assert "SENSITIVE_RAW_STDERR_SHOULD_NEVER_LEAK" not in raw, raw
assert "Bearer secret" not in raw, raw
d = json.loads(raw)
assert d["remote_ok"] is True
assert len(d["plan_errors"]) == 10, len(d["plan_errors"])
by_cls = {e["class"]: e for e in d["plan_errors"]}
assert by_cls["evals-gt7d"].get("error_code") == "store_unqualified", by_cls["evals-gt7d"]
assert by_cls["pg-dumps-old"].get("error_code") == "unknown_error", by_cls["pg-dumps-old"]
assert by_cls["agy-sessions"].get("error_code") == "timeout", by_cls["agy-sessions"]
' "$h_out" && ok "w5: ap-disk-archive-hook parses valid error_code, rejects invalid codes, reports timeout, leaks nothing" || bad "w5 hook test failed: $h_out"
}

# spec: specs/ap/archive.md#R1
# spec: specs/ap/archive.md#R21
# spec: specs/ap/archive.md#R47
test_prove_fetches_pinned_key_and_cleans_up() {
  local pstate=$t/state-prove pshm
  mkdir -m 0700 -p "$pstate"
  pshm=$(mktemp -d /dev/shm/ap-prove-sh.XXXXXX)
  # Clean up pshm even on failure.
  local saved=$state
  state=$pstate; export AP_ARCHIVE_STATE=$pstate
  reset
  AP_ARCHIVE_NOW=2026-12-11T14:20:00Z run upload session-records
  local pid=$(js "$(out)" 'r["id"]')
  [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["state"]')" = verified ] || bad "prove setup upload rc=$rc"
  # Unpinned latest version is refused usage without touching gcloud.
  reset; AP_DRILL_VERSION=latest AP_DRILL_SHM_BASE=$pshm run prove "$pid"
  { [ "$rc" -eq 2 ] && err_is usage && [ ! -s "$t/out" ] && [ "$(calls 'gcloud ')" -eq 0 ] && [ -z "$(ls -A "$pshm")" ]; } \
    && ok "prove refuses unpinned version latest (usage) without calling gcloud" || bad "prove latest rc=$rc $(cat "$t/err")"
  # Failing or empty gcloud leaves state verified and removes the /dev/shm directory.
  reset; GCLOUD_FAIL=1 AP_DRILL_SHM_BASE=$pshm run prove "$pid"
  local f1=$rc fe1=$(cat "$t/err") fo1=$(out)
  reset; GCLOUD_EMPTY=1 AP_DRILL_SHM_BASE=$pshm run prove "$pid"
  { [ "$f1" -eq 3 ] && [ "$fe1" = '{"error":{"code":"stream_failed"}}' ] && [ "$(js "$fo1" 'r["state"]')" = verified ] \
    && [ "$rc" -eq 3 ] && err_is stream_failed && [ "$(js "$(out)" 'r["state"]')" = verified ] \
    && [ "$(js "$(last "$pid")" 'r["state"]')" = verified ] && [ -z "$(ls -A "$pshm")" ]; } \
    && ok "prove: failing or empty gcloud answers stream_failed (exit 3), keeps verified and cleans /dev/shm" || bad "prove gcloud fail $f1/$rc"
  # Happy path: fetches pinned version 1, runs check-restore, writes restorable, cleans /dev/shm.
  reset; AP_DRILL_SHM_BASE=$pshm run prove "$pid"
  local prec=$(out) gc=$(grep '^gcloud ' "$FAKE_LOG" | head -n 1)
  { [ "$rc" -eq 0 ] && [ ! -s "$t/err" ] && [ "$(js "$prec" 'r["state"]')" = restorable ] && [ "$(last "$pid")" = "$prec" ] \
    && [ "$gc" = "gcloud secrets versions access 1 --secret vps-store-backup-key-2026-12 --project project-7a7ef156-6ea9-43dd-a46" ] \
    && [ "$(calls 'rclone cat ')" -eq 1 ] && [ "$(calls 'gpgconf ')" -ge 1 ] && [ -z "$(ls -A "$pshm")" ] && homes_gone; } \
    && ok "prove: fetches pinned version 1, verifies archive to restorable, kills gpg-agent and cleans /dev/shm" || bad "prove ok rc=$rc gc=[$gc] shm=[$(ls -A "$pshm")]"
  # Already restorable or unknown id refuses before gcloud.
  reset; AP_DRILL_SHM_BASE=$pshm run prove "$pid"; local r1=$rc e1=$(cat "$t/err")
  run prove no-such-id
  { [ "$r1" -eq 2 ] && [ "$e1" = '{"error":{"code":"record_not_verified"}}' ] && [ "$rc" -eq 2 ] && err_is unknown_record \
    && [ "$(calls 'gcloud ')" -eq 0 ] && [ -z "$(ls -A "$pshm")" ]; } \
    && ok "prove refuses restorable (record_not_verified) and unknown id (unknown_record) without calling gcloud" || bad "prove refusals $r1 $rc"
  rmdir -- "$pshm"
  state=$saved; export AP_ARCHIVE_STATE=$state
}

# spec: specs/ap/archive.md#R8
# spec: specs/ap/archive.md#R26
# spec: specs/ap/archive.md#R40
# spec: specs/ap/archive.md#R41
test_protected_sessions_and_dirs_kept_whole() {
  local pr_root=$t/p/protect pr_state=$t/state-protect pr_work=$t/work-protect pr_proc=$t/proc-protect
  mkdir -p "$pr_root" "$pr_work" "$pr_proc"
  mkdir -m 0700 -p "$pr_state"
  local saved=$state
  state=$pr_state; export AP_ARCHIVE_STATE=$pr_state
  # Protected Claude sessions across root and home: upload still includes them (uploading does not change).
  mk "$pr_root/projects/-root-workspace-work-edu-x/s1.jsonl" '{"s":1}' "$old"
  mk "$pr_root/projects/-root-workspace-work-edu-x/s1/a.txt" 'edu file' "$old"
  mk "$pr_root/projects/-root-workspace-work-phone-y/s2.jsonl" '{"s":2}' "$old"
  mk "$pr_root/homes/h1/projects/-root-workspace-work-ws-a-wt-academy-platform/s3.jsonl" '{"s":3}' "$old"
  mk "$pr_root/projects/-root-workspace-work-ws-a-wt-phone-harness-workspace-fix/s4.jsonl" '{"s":4}' "$old"
  mk "$pr_root/projects/-tmp-ambig-prot/s5.jsonl" '{"type":"x"}' "$old"
  printf '{"cwd":"/root/workspace/work/edu-secret"}\n' >> "$pr_root/projects/-tmp-ambig-prot/s5.jsonl"
  touch -d "@$old" "$pr_root/projects/-tmp-ambig-prot/s5.jsonl"
  mk "$pr_root/projects/-tmp-ambig-prot/s5/sub.txt" 'sub of s5' "$old"
  mk "$pr_root/projects/-tmp-ambig-unreadable/s6.jsonl" '{"no":"cwd"}' "$old"
  # Unprotected neighbours (deleted by prune).
  mk "$pr_root/projects/-root-workspace-work-education-x/n1.jsonl" '{"n":1,"cwd":"/root/workspace/work/education-x"}' "$old"
  mk "$pr_root/projects/-root-workspace-work-telephone-y/n2.jsonl" '{"n":2,"cwd":"/root/workspace/work/telephone-y"}' "$old"
  mk "$pr_root/projects/-root-workspace-work-ws-edu-notes/n3.jsonl" '{"n":3,"cwd":"/root/workspace/work/ws-edu-notes"}' "$old"
  mk "$pr_root/projects/-tmp-ambig-ok/n4.jsonl" '{"cwd":"/root/workspace/work/telephone-y"}' "$old"
  local roots="$pr_root:$pr_root/homes/h1"
  reset
  AP_ARCHIVE_ROOTS=$roots AP_ARCHIVE_NOW=2026-12-11T14:50:00Z run upload session-records
  local pid; pid=$(js "$(out)" 'r["id"]')
  { [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["files"]')" = 12 ]; } \
    || bad "protect upload rc=$rc $(out) $(cat "$t/err")"
  run check-restore "$pid" --key-file "$key"
  [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["state"]')" = restorable ] || bad "protect check-restore rc=$rc"
  word w-protect granted deletion "ap-archive:session-records:$pid"
  reset
  AP_ARCHIVE_ROOTS=$roots AP_ARCHIVE_PROC=$pr_proc run prune "$pid" --owner-word w-protect --client lead-cli --agent lead-agent --session sess-p
  local pout; pout=$(out)
  local pl; pl=$(python3 -I -c 'import json, sys; print([l for l in open(sys.argv[1]) if json.loads(l)["id"] == sys.argv[2]][-2].strip())' "$pr_state/log.jsonl" "$pid")
  { [ "$rc" -eq 0 ] && [ "$(js "$pout" 'r["state"]')" = closed ] \
    && [ "$(js "$pout" 'r["deleted"]')" = 2 ] && [ "$(js "$pout" 'r["kept_protected"]')" = 10 ] \
    && [ "$(js "$pl" 'r["kept_protected"]')" = 10 ] \
    && ! grep -q 'kept_protected' "$t/ont-bodies.log" \
    && [ -f "$pr_root/projects/-root-workspace-work-edu-x/s1.jsonl" ] \
    && [ -f "$pr_root/projects/-root-workspace-work-edu-x/s1/a.txt" ] \
    && [ -f "$pr_root/projects/-root-workspace-work-phone-y/s2.jsonl" ] \
    && [ -f "$pr_root/homes/h1/projects/-root-workspace-work-ws-a-wt-academy-platform/s3.jsonl" ] \
    && [ -f "$pr_root/projects/-root-workspace-work-ws-a-wt-phone-harness-workspace-fix/s4.jsonl" ] \
    && [ -f "$pr_root/projects/-tmp-ambig-prot/s5.jsonl" ] \
    && [ -f "$pr_root/projects/-tmp-ambig-prot/s5/sub.txt" ] \
    && [ -f "$pr_root/projects/-tmp-ambig-unreadable/s6.jsonl" ] \
    && [ -f "$pr_root/projects/-root-workspace-work-education-x/n1.jsonl" ] \
    && [ -f "$pr_root/projects/-root-workspace-work-ws-edu-notes/n3.jsonl" ] \
    && [ ! -e "$pr_root/projects/-root-workspace-work-telephone-y/n2.jsonl" ] \
    && [ ! -e "$pr_root/projects/-tmp-ambig-ok/n4.jsonl" ]; } \
    && ok "session-records prune: uploads all 12 files; deletes 2 neighbours; keeps 10 protected files whole (kept_protected=10)" \
    || bad "protect session prune rc=$rc $pout $(cat "$t/err")"

  # task-dirs plan: uploading does not change; only edu-lessons is skipped, while edu-x and phone-y stay selected.
  local old8=$(( $(ep 2026-12-11T14:00:00Z) - 8 * 86400 ))
  mk "$pr_work/edu-lessons/l.txt" 'lesson' "$old8"
  mk "$pr_work/edu-x/a.txt" 'edu' "$old8"
  mk "$pr_work/phone-y/b.txt" 'phone' "$old8"
  mk "$pr_work/education-x/c.txt" 'education' "$old8"
  mk "$pr_work/telephone-y/d.txt" 'telephone' "$old8"
  mk "$pr_work/ws-edu-notes/e.txt" 'ws-edu' "$old8"
  mk "$pr_work/ws-with-ap/wt/academy-platform/f.txt" 'ap' "$old8"
  cp "$t/store.json" "$t/store.prot-saved"
  python3 -I -c 'import json, sys; json.dump({"intent": [], "hold": [], "unit": []}, open(sys.argv[1], "w"))' "$t/store.json"
  reset
  AP_ARCHIVE_WORK=$pr_work AP_ARCHIVE_PROC=$pr_proc AP_ARCHIVE_NOW=2026-12-11T14:55:00Z run plan task-dirs
  local td_plan; td_plan=$(out)
  { [ "$rc" -eq 0 ] && [ "$(js "$td_plan" 'r["sessions"]')" = 6 ] && [ "$(js "$td_plan" 'r["files"]')" = 6 ]; } \
    && ok "task-dirs plan: skips only edu-lessons; still selects edu-x, phone-y, wt/academy-platform and neighbours" \
    || bad "protect task-dirs plan rc=$rc $td_plan $(cat "$t/err")"
  reset
  AP_ARCHIVE_WORK=$pr_work AP_ARCHIVE_PROC=$pr_proc AP_ARCHIVE_NOW=2026-12-11T14:55:00Z run upload task-dirs
  local td_up; td_up=$(out)
  local td_uid; td_uid=$(js "$td_up" 'r["id"]')
  { [ "$rc" -eq 0 ] && [ "$(js "$td_up" 'r["files"]')" = 6 ] \
    && zcat "$pr_state/$td_uid.manifest.gz" | grep -q 'ws-with-ap/wt/academy-platform/f.txt'; } \
    && ok "task-dirs upload: uploads ws-with-ap/wt/academy-platform unchanged" \
    || bad "protect task-dirs upload rc=$rc $td_up $(cat "$t/err")"
  run check-restore "$td_uid" --key-file "$key"
  [ "$rc" -eq 0 ] && [ "$(js "$(out)" 'r["state"]')" = restorable ] || bad "protect td check-restore rc=$rc"
  word w-protect-tdup granted deletion "ap-archive:task-dirs:$td_uid"
  reset
  AP_ARCHIVE_WORK=$pr_work AP_ARCHIVE_PROC=$pr_proc run prune "$td_uid" --owner-word w-protect-tdup --client lead-cli --agent lead-agent --session sess-ptdu
  local td_uout; td_uout=$(out)
  { [ "$rc" -eq 0 ] && [ "$(js "$td_uout" 'r["deleted"]')" = 1 ] && [ "$(js "$td_uout" 'r["kept_protected"]')" = 5 ] \
    && [ -f "$pr_work/edu-x/a.txt" ] && [ -f "$pr_work/phone-y/b.txt" ] \
    && [ -f "$pr_work/education-x/c.txt" ] && [ -f "$pr_work/ws-edu-notes/e.txt" ] \
    && [ -f "$pr_work/ws-with-ap/wt/academy-platform/f.txt" ] \
    && [ ! -e "$pr_work/telephone-y/d.txt" ]; } \
    && ok "task-dirs uploaded manifest prune: deletes telephone-y; keeps edu-x, phone-y, education-x, ws-edu-notes and ws-with-ap whole (kept_protected=5)" \
    || bad "protect task-dirs uploaded prune rc=$rc $td_uout $(cat "$t/err")"

  # Pre-change task-dirs manifest with edu-x, phone-y, education-x, ws-edu-notes and telephone-y.
  mk "$pr_work/telephone-y/d.txt" 'telephone' "$old8"
  local td_old_id="task-dirs-older-7d-20261211T145600Z-00000000"
  python3 -I -c '
import gzip, hashlib, json, os, sys
state, rid, work = sys.argv[1:4]
rows = []
for name in ("edu-x/a.txt", "phone-y/b.txt", "education-x/c.txt", "telephone-y/d.txt", "ws-edu-notes/e.txt"):
    p = os.path.join(work, name)
    st = os.lstat(p)
    rows.append({"path": p.lstrip("/"), "size": st.st_size, "mtime_ns": st.st_mtime_ns,
                 "st_ino": st.st_ino, "ctime_ns": st.st_ctime_ns,
                 "sha256": hashlib.sha256(open(p, "rb").read()).hexdigest()})
rows.sort(key=lambda r: r["path"])
data = "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows).encode()
sha = hashlib.sha256(data).hexdigest()
open(os.path.join(state, rid + ".manifest.gz"), "wb").write(gzip.compress(data, mtime=0))
rec = {"id": rid, "class": "task-dirs", "cutoff": "2026-12-04T14:56:00Z", "work_root": work,
       "sessions": 5, "files": 5, "bytes": sum(r["size"] for r in rows), "links_skipped": 0,
       "remote": "r:vps-task-dirs-enc/" + rid + ".tar.zst.gpg", "remote_id": "x", "md5": "0",
       "remote_bytes": 1, "sha256": sha, "recipient_sha256": "0", "state": "restorable"}
open(os.path.join(state, "log.jsonl"), "a").write(json.dumps(rec, separators=(",", ":")) + "\n")
' "$pr_state" "$td_old_id" "$pr_work"
  word w-protect-td granted deletion "ap-archive:task-dirs:$td_old_id"
  reset
  AP_ARCHIVE_WORK=$pr_work AP_ARCHIVE_PROC=$pr_proc run prune "$td_old_id" --owner-word w-protect-td --client lead-cli --agent lead-agent --session sess-ptd
  local td_out; td_out=$(out)
  { [ "$rc" -eq 0 ] && [ "$(js "$td_out" 'r["deleted"]')" = 1 ] && [ "$(js "$td_out" 'r["kept_protected"]')" = 4 ] \
    && [ -f "$pr_work/edu-x/a.txt" ] && [ -f "$pr_work/phone-y/b.txt" ] \
    && [ -f "$pr_work/education-x/c.txt" ] && [ -f "$pr_work/ws-edu-notes/e.txt" ] \
    && [ ! -e "$pr_work/telephone-y/d.txt" ]; } \
    && ok "task-dirs pre-change manifest prune: deletes telephone-y; keeps edu-x, phone-y, education-x and ws-edu-notes whole (kept_protected=4)" \
    || bad "protect task-dirs prune rc=$rc $td_out $(cat "$t/err")"

  # plan-rebuildable deletes without an archive: excludes protected words; selects git-ignored neighbours.
  local rb_work=$t/work-protect-rb
  local rbd
  for rbd in edu-x:target phone-y:node_modules education-x:target telephone-y:node_modules ws-edu-notes:.venv academyish:target; do
    local d=${rbd%%:*} sub=${rbd#*:}
    mkdir -p "$rb_work/$d"
    git init -q -b main "$rb_work/$d"
    git -C "$rb_work/$d" config user.email t@example.com
    git -C "$rb_work/$d" config user.name t
    printf '%s/\n' "$sub" > "$rb_work/$d/.gitignore"
    git -C "$rb_work/$d" add .gitignore
    git -C "$rb_work/$d" commit -q -m init
    mk "$rb_work/$d/$sub/f.o" "$d" "$old8"
    find "$rb_work/$d" -exec touch -h -d "@$old8" {} +
  done
  reset
  AP_ARCHIVE_WORK=$rb_work AP_ARCHIVE_PROC=$pr_proc AP_ARCHIVE_NOW=2026-12-11T14:57:00Z run plan-rebuildable
  local rb_plan; rb_plan=$(out)
  { [ "$rc" -eq 0 ] && [ "$(js "$rb_plan" 'r["count"]')" = 2 ] \
    && [ "$(js "$rb_plan" '",".join(sorted(d.split("/")[-2] for d in r["dirs"]))')" = "academyish,telephone-y" ]; } \
    && ok "plan-rebuildable: excludes edu-x, phone-y, education-x, ws-edu-notes; selects academyish, telephone-y" \
    || bad "protect plan-rebuildable rc=$rc $rb_plan $(cat "$t/err")"

  cp "$t/store.prot-saved" "$t/store.json"
  state=$saved; export AP_ARCHIVE_STATE=$state
}

test_prove_fetches_pinned_key_and_cleans_up
test_task_dirs_plan_upload_verify_and_prune
test_task_dirs_mid_prune_recheck_and_partial_git_retry
test_rebuildable_plan_and_prune
test_rebuildable_proc_scan_is_batched_and_lock_released
test_w5_rclone_config_hook_and_cold_classes
test_protected_sessions_and_dirs_kept_whole
state=$t/state; export AP_ARCHIVE_STATE=$state; unset ONT_ROLE ONT_AGENT AP_ARCHIVE_PROC

# The invariants across every run.
reset
! grep -q '^FORBIDDEN\|^OVERWRITE\|^fake gpg: bad home\|^fake zstd' "$t/calls-all.log" && [ "$(sed -n 's/^rclone \([a-z]*\) .*/\1/p' "$t/calls-all.log" | sort -u | tr '\n' ' ')" = "cat lsjson rcat " ] \
  && ! grep '^ont ' "$t/calls-all.log" | grep -qv '^ont \(get\|search\|action validate --client [^ ]*\|action apply --client [^ ]*\)$' \
  && ! grep '^action ' "$t/ont-bodies.log" | grep -qv '"action_type":"use_owner_word"' \
  && ok "no rclone verb but lsjson, rcat and cat, no object overwritten; no ont call but get, search, and action validate and apply of use_owner_word" || bad "forbidden: $(grep '^FORBIDDEN\|^OVERWRITE\|^fake gpg\|^fake zstd' "$t/calls-all.log") $(grep '^ont ' "$t/calls-all.log" | sort -u)"
! grep -q SECRET_TOKEN "$t/all-output" "$state/log.jsonl" && ! grep -q 'PUBKEY-ONE\|KEY ' "$t/all-output" && ok "no output and no record holds what gpg or rclone printed, a key or a recipient" || bad "secret printed"
tree_sums > "$t/tree.after"; cmp -s "$t/tree.before" "$t/tree.after" && ok "no file of the tree is changed or deleted by any run" || bad "tree changed at the end"
[ -z "$(ls -A "$t/tmp")" ] && [ "$(ls -A "$state" | grep -v '\.manifest\.gz$' | tr '\n' ' ')" = "lock log.jsonl " ] && ok "after every run the state directory holds the lock, the log and manifests only" || bad "state: $(state_files)"

[ "$fails" -eq 0 ] && echo "test-ap-archive: ok" || { echo "test-ap-archive: $fails failed"; exit 1; }
