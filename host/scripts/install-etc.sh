#!/usr/bin/env bash
# Install the host's policy file from reviewed source, or put a kept copy back.
#   host/scripts/install-etc.sh install <commit> [--past <commit>:<reason>]...
#   host/scripts/install-etc.sh check [<commit>]
#   host/scripts/install-etc.sh rollback <kept file>
# The one target is host/etc/agent-platform/policy.json -> /etc/agent-platform/policy.json. No other path
# of the host is ever written. AP_ETC_ROOT (default empty) prefixes every host path, for the tests.
# The script reads the commit from the objects of the Git repository of its working directory (ap deliver runs it
# from its clone of this repository, which has no remote): no clone, no fetch, no remote, and nothing is written
# into that repository; the staged bytes lie in a directory of mktemp -d.
# Exit codes: 0 done (check: same), 1 check differs / a failure after a write began, 2 refused before any write.
# Order of install: lock, the record, the repository, the accepted check of every main merge from the first one
# whose first parent does not hold the recorded commit up to <commit>, stage the file, `ap policy check` on the staged
# bytes, target checks, the guard of the model lists (`ap policy guard`, specs/ap/policy.md R28), the kept copy (read
# back) and the write by rename (read back) unless the target already holds the bytes, the record.
set -euo pipefail
umask 077
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR GIT_OBJECT_DIRECTORY \
  GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_NAMESPACE GIT_CEILING_DIRECTORIES

REPOSITORY=park-kyungchan/lifecycle-platform
SOURCE_REL=host/etc/agent-platform/policy.json
NAME=policy.json

refuse() { printf '%s\n' "$*" >&2; exit 2; }
fail() { printf '%s\n' "$*" >&2; exit 1; }

# ---- the roots ---------------------------------------------------------------------------------
ROOT=${AP_ETC_ROOT:-}
if [[ -n $ROOT ]]; then
  [[ $ROOT == /* ]] || refuse "etc_root_invalid not_absolute"
  [[ $ROOT != */ ]] || refuse "etc_root_invalid trailing_slash"
  resolved=$(realpath -m -- "$ROOT") || refuse "etc_root_invalid unresolvable"
  case $resolved in
    /etc | /etc/*) refuse "etc_root_invalid under_etc" ;;
  esac
fi
TARGET_DIR=$ROOT/etc/agent-platform
TARGET=$TARGET_DIR/$NAME
STATE_DIR=$ROOT/var/lib/agent-platform/etc
LOCK=$STATE_DIR/lock
RECORD=$STATE_DIR/installed
BACKUP_DIR=$ROOT/var/backups/agent-platform-etc
REPO=

STAGE=
TMP_TARGET=
TMP_RECORD=
cleanup() {
  [[ -z $STAGE ]] || rm -rf -- "$STAGE"
  [[ -z $TMP_TARGET ]] || rm -f -- "$TMP_TARGET"
  [[ -z $TMP_RECORD ]] || rm -f -- "$TMP_RECORD"
}
trap cleanup EXIT

usage() {
  refuse "usage: install-etc.sh install <commit> [--past <commit>:<reason>]... | check [<commit>] | rollback <kept file>"
}

digest() { sha256sum -- "$1" | cut -d' ' -f1; }
is_commit() { [[ ${1:-} =~ ^[0-9a-f]{40}$ ]]; }
# A directory whose literal path is its real path: no symbolic link in any component.
plain_dir() { [[ -d $1 && ! -L $1 && "$(realpath -e -- "$1" 2>/dev/null)" == "$1" ]]; }

# ---- the lock and the record ---------------------------------------------------------------------
take_lock() {
  if [[ ! -e $STATE_DIR ]]; then
    mkdir -p -- "$(dirname -- "$STATE_DIR")"
    mkdir -m 0700 -- "$STATE_DIR"
  fi
  plain_dir "$STATE_DIR" || refuse "target_not_regular $STATE_DIR"
  [[ ! -L $LOCK ]] || refuse "target_not_regular $LOCK"
  exec 9>>"$LOCK"
  flock -n 9 || refuse "busy $LOCK"
}

REC_COMMIT=     # the installed commit, "none" when only a rollback wrote the record, empty without a record
REC_SHA=        # the digest of the policy file this script last wrote
read_record() {
  REC_COMMIT=
  REC_SHA=
  [[ -e $RECORD || -L $RECORD ]] || return 0
  [[ -f $RECORD && ! -L $RECORD ]] || refuse "target_not_regular $RECORD"
  local lines
  mapfile -t lines <"$RECORD"
  if [[ ${#lines[@]} -ne 2 ]] || ! [[ ${lines[0]} =~ ^commit\ ([0-9a-f]{40}|none)$ ]]; then
    refuse "record_invalid $RECORD"
  fi
  REC_COMMIT=${BASH_REMATCH[1]}
  if ! [[ ${lines[1]} =~ ^sha256\ $NAME\ ([0-9a-f]{64})$ ]]; then
    refuse "record_invalid $RECORD"
  fi
  REC_SHA=${BASH_REMATCH[1]}
}
write_record() { # <commit|none> <sha256>
  TMP_RECORD=$(mktemp "$STATE_DIR/.installed.XXXXXX") || return 1
  printf 'commit %s\nsha256 %s %s\n' "$1" "$NAME" "$2" >"$TMP_RECORD" || return 1
  mv -T -- "$TMP_RECORD" "$RECORD" || return 1
  TMP_RECORD=
}

# ---- the repository ----------------------------------------------------------------------------------
g() { git -C "$REPO" --no-optional-locks -c core.hooksPath=/dev/null -c gc.auto=0 -c maintenance.auto=false "$@"; }

# The Git repository of the working directory, whose objects hold the commits: no remote is read.
prepare_repo() {
  REPO=$(git rev-parse --show-toplevel 2>/dev/null) || refuse "repository_invalid not_a_repository $PWD"
  [[ -n $REPO ]] || refuse "repository_invalid not_a_repository $PWD"
}
commit_known() { # <commit>: a commit of the repository's objects
  g cat-file -e "$1^{commit}" 2>/dev/null
}

source_ok() { # <commit>: the policy file is a regular blob there
  local line mode
  line=$(g ls-tree "$1" -- "$SOURCE_REL") || return 1
  mode=${line%% *}
  [[ $mode == 100644 || $mode == 100755 ]] && [[ $line == *" blob "* ]]
}

# ---- the accepted check --------------------------------------------------------------------------
# ap deliver's step 6 for this repository: a merge whose second parent has the merge's tree and for which
# the store holds a closed accepting review of kind packet for that head, this repository and the number of
# the merge's subject. A review that `ap unit run` carried to an updated head (`carried_from`, no
# `pull_request`) counts by the number of the review it was carried from: that review is read with `ont get`,
# must be of kind packet, closed, accept and of this repository, and holds the number or is itself carried,
# followed the same way, at most 20 reviews in all. A `pull_request` that is present is never looked past.
# The store is read through `ont search` and `ont get`; no GitHub read. A review keeps the repository it was
# stored under: an old name of the regroup reads as its new one (specs/ap/unit.md R55), so a review of
# park-kyungchan/agent-platform counts for park-kyungchan/lifecycle-platform and the other way round.
REVIEW_PY=$(
  cat <<'PY'
import json, subprocess, sys

repo, head, pr = sys.argv[1], sys.argv[2], int(sys.argv[3])
RENAMED = {
    "park-kyungchan/agent-platform": "park-kyungchan/lifecycle-platform",
    "park-kyungchan/education-platform": "park-kyungchan/academy-platform",
}


def same(r):
    """True when r names this repository, by its name or an old name of it."""
    return isinstance(r, str) and RENAMED.get(r, r) == RENAMED.get(repo, repo)


def field(o, k):
    return (((o.get("head") or {}).get("fields") or {}).get(k) or {}).get("value")


def complete(i):
    if not isinstance(i, dict) or not isinstance(i.get("namespace"), dict):
        return False
    names = [i.get("object_type"), i.get("native_key")]
    names += [i["namespace"].get("instance"), i["namespace"].get("account")]
    return all(isinstance(n, str) and n for n in names)


MAX_CHAIN = 20


def gfields(o):  # the fields of the newest observation of an `ont get` object
    obs = o.get("observations")
    if not isinstance(obs, list) or not obs or not isinstance(obs[-1], dict):
        raise ValueError("no observation")
    f = obs[-1].get("fields")
    if not isinstance(f, dict):
        raise ValueError("no fields")
    return f


def gvalue(f, k):
    return (f.get(k) or {}).get("value")


def is_number(n):
    return isinstance(n, int) and not isinstance(n, bool)


def followed(ref):
    """True when the chain of carried reviews that starts at ref ends at pull request pr."""
    seen = 1  # the carried review found by the search is the first of the at most MAX_CHAIN
    while True:
        if seen >= MAX_CHAIN or not isinstance(ref, dict) or ref.get("object_type") != "review":
            return False
        seen += 1
        try:
            p = subprocess.run(["ont", "get"], input=json.dumps({"id": ref}).encode(), capture_output=True, timeout=60)
            v = json.loads(p.stdout)
            ok = p.returncode == 0 and v["status"] == "ok"
            objects = v["result"]["objects"]
            f = gfields(objects[0]) if ok else None
        except Exception:
            sys.exit(2)
        if not ok:
            sys.exit(2)
        if not (
            gvalue(f, "kind") == "packet"
            and gvalue(f, "status") == "closed"
            and gvalue(f, "verdict") == "accept"
            and same(gvalue(f, "repository"))
        ):
            return False
        number = gvalue(f, "pull_request")
        if number is not None:
            return is_number(number) and number == pr
        ref = gvalue(f, "carried_from")


query = {
    "object_type": "review",
    "where": {"all": [{"eq": ["kind", "packet"]}, {"eq": ["head", head]}, {"eq": ["status", "closed"]}]},
    "limit": 200,
}
for _ in range(20):
    try:
        p = subprocess.run(["ont", "search"], input=json.dumps(query).encode(), capture_output=True, timeout=60)
        v = json.loads(p.stdout)
        result = v["result"]
        objects = result["objects"]
        ok = p.returncode == 0 and v["status"] == "ok" and result["basis"]["qualified"] is True
        ok = ok and isinstance(objects, list)
    except Exception:
        sys.exit(2)
    if not ok:
        sys.exit(2)
    for o in objects:
        number = field(o, "pull_request")
        if (
            field(o, "kind") == "packet"
            and field(o, "head") == head
            and field(o, "status") == "closed"
            and field(o, "verdict") == "accept"
            and same(field(o, "repository"))
            and complete(o.get("id"))
        ):
            if is_number(number) and number == pr:
                sys.exit(0)
            if number is None and field(o, "carried_from") is not None and followed(field(o, "carried_from")):
                sys.exit(0)
    cont = result.get("continuation")
    if cont is None:
        sys.exit(1)
    query["continuation"] = cont
sys.exit(2)
PY
)

MERGE_PY=$(
  cat <<'PY'
import json, subprocess, sys

repo, commit = sys.argv[1], sys.argv[2]
RENAMED = {
    "park-kyungchan/agent-platform": "park-kyungchan/lifecycle-platform",
    "park-kyungchan/education-platform": "park-kyungchan/academy-platform",
}


def same(r):
    """True when r names this repository, by its name or an old name of it."""
    return isinstance(r, str) and RENAMED.get(r, r) == RENAMED.get(repo, repo)


def field(o, k):
    return (((o.get("head") or {}).get("fields") or {}).get(k) or {}).get("value")


def complete(i):
    if not isinstance(i, dict) or not isinstance(i.get("namespace"), dict):
        return False
    names = [i.get("object_type"), i.get("native_key")]
    names += [i["namespace"].get("instance"), i["namespace"].get("account")]
    return all(isinstance(n, str) and n for n in names)


query = {
    "object_type": "merge",
    "where": {
        "all": [
            {"eq": ["outcome", "landed"]},
            {"eq": ["merged_commit", commit]},
            {"eq": ["check_conclusion", "success"]},
        ]
    },
    "limit": 200,
}
for _ in range(20):
    try:
        p = subprocess.run(["ont", "search"], input=json.dumps(query).encode(), capture_output=True, timeout=60)
        v = json.loads(p.stdout)
        result = v["result"]
        objects = result["objects"]
        ok = p.returncode == 0 and v["status"] == "ok" and result["basis"]["qualified"] is True
        ok = ok and isinstance(objects, list)
    except Exception:
        sys.exit(2)
    if not ok:
        sys.exit(2)
    for o in objects:
        if (
            field(o, "status") == "closed"
            and field(o, "outcome") == "landed"
            and field(o, "merged_commit") == commit
            and field(o, "check_conclusion") == "success"
            and same(field(o, "repository"))
            and complete(o.get("id"))
        ):
            sys.exit(0)
    cont = result.get("continuation")
    if cont is None:
        sys.exit(1)
    query["continuation"] = cont
sys.exit(2)
PY
)

SUBJECT_RE='^Merge pull request #([1-9][0-9]*) from '
accepted_one() { # <commit>: pinned tree test via ap deliver accepts, subject, closed accepting review, and checked merge for machine_merge
  local commit=$1 accept_out tree parents subject pr rc=0
  accept_out=$(timeout 60 ap deliver accepts --clone "$REPO" "$commit" 2>/dev/null) || rc=$?
  tree=$(python3 -I -c 'import json, sys
try:
    d = json.loads(sys.argv[1])
    print(d["tree"] if isinstance(d, dict) and isinstance(d.get("tree"), str) else "")
except Exception:
    print("")' "$accept_out")
  case $rc in
    0)
      [[ $tree == second_parent || $tree == machine_merge ]] || refuse "not_accepted $commit"
      ;;
    1)
      if [[ $tree == differs ]]; then
        refuse "tree_differs $commit"
      fi
      refuse "not_accepted $commit"
      ;;
    *)
      refuse "not_accepted $commit"
      ;;
  esac
  parents=$(g rev-list --parents -n 1 "$commit") || refuse "not_accepted $commit"
  # shellcheck disable=SC2206
  parents=($parents)
  [[ ${#parents[@]} -eq 3 ]] || refuse "not_accepted $commit"
  subject=$(g log -n 1 --format=%s "$commit") || refuse "not_accepted $commit"
  [[ $subject =~ $SUBJECT_RE ]] || refuse "not_accepted $commit"
  pr=${BASH_REMATCH[1]}
  rc=0
  python3 -I -c "$REVIEW_PY" "$REPOSITORY" "${parents[2]}" "$pr" || rc=$?
  case $rc in
    0) ;;
    1) refuse "not_accepted $commit" ;;
    *) refuse "store_unreadable $commit" ;;
  esac
  if [[ $tree == machine_merge ]]; then
    rc=0
    python3 -I -c "$MERGE_PY" "$REPOSITORY" "$commit" || rc=$?
    case $rc in
      0) ;;
      1) refuse "not_accepted $commit" ;;
      *) refuse "store_unreadable $commit" ;;
    esac
  fi
}

PAST_COMMITS=()
PAST_REASONS=()
accepted_chain() { # <commit>: the commits after the recorded one up to <commit>
  local commit=$1 at parent rc i p found
  local chain=()
  commit_known "$commit" || refuse "commit_unknown $commit"
  if [[ -n $REC_COMMIT && $REC_COMMIT != none ]]; then
    commit_known "$REC_COMMIT" || refuse "record_invalid $REC_COMMIT"
    [[ $REC_COMMIT != "$commit" ]] || refuse "not_forward $commit"
    # Forward: the recorded commit is an ancestor of <commit> through any parent (also through the second parent
    # of the merge that imported this tree's history).
    rc=0
    g merge-base --is-ancestor "$REC_COMMIT" "$commit" || rc=$?
    case $rc in
      0) ;;
      1) refuse "not_forward $commit" ;;
      *) refuse "history_unreadable $commit" ;;
    esac
    # The first-parent walk from <commit> stops at the recorded commit, or at the first merge M whose first parent
    # does not hold it; the commits from M (or after the recorded commit) up to <commit> are judged, oldest first.
    at=$commit
    while [[ $at != "$REC_COMMIT" ]]; do
      chain=("$at" "${chain[@]}")
      parent=$(g rev-parse --verify --quiet "$at^1^{commit}") || break
      rc=0
      g merge-base --is-ancestor "$REC_COMMIT" "$parent" || rc=$?
      case $rc in
        0) at=$parent ;;
        1) break ;;
        *) refuse "history_unreadable $parent" ;;
      esac
    done
  else
    chain=("$commit")
  fi
  for p in "${PAST_COMMITS[@]}"; do
    found=false
    for i in "${chain[@]}"; do [[ $i == "$p" ]] && found=true; done
    [[ $found == true ]] || refuse "past_not_on_chain $p"
  done
  for i in "${chain[@]}"; do
    found=
    for p in "${!PAST_COMMITS[@]}"; do
      if [[ ${PAST_COMMITS[$p]} == "$i" && $i != "$commit" ]]; then found=$p; fi
    done
    if [[ -n $found ]]; then
      printf 'stepped_over %s %s\n' "$i" "${PAST_REASONS[$found]}"
      continue
    fi
    accepted_one "$i"
  done
}

# ---- target checks, the kept copy and the write ---------------------------------------------------------
target_checks() {
  plain_dir "$TARGET_DIR" || refuse "target_not_regular $TARGET"
  [[ -f $TARGET && ! -L $TARGET ]] || refuse "target_not_regular $TARGET"
}

# put_bytes <source file> <sha256 of it>: keep the current bytes, write the source over the target by
# rename, read it back. Sets KEPT. The target keeps its old bytes on every failure but a read-back
# mismatch, where the kept bytes go back by the same rename.
KEPT=
put_bytes() {
  local src=$1 sum=$2 stamp prev_mode target_mode owner restore
  target_checks
  if [[ ! -e $BACKUP_DIR && ! -L $BACKUP_DIR ]]; then
    mkdir -p -- "$(dirname -- "$BACKUP_DIR")"
    mkdir -m 0700 -- "$BACKUP_DIR"
  fi
  plain_dir "$BACKUP_DIR" || refuse "target_not_regular $BACKUP_DIR"
  stamp=$(date -u +%Y%m%dT%H%M%SZ)
  KEPT=$BACKUP_DIR/$NAME.before-$stamp
  [[ ! -e $KEPT && ! -L $KEPT ]] || refuse "kept_exists $KEPT"
  (
    set -C
    cat -- "$TARGET" >"$KEPT"
  ) 2>/dev/null || refuse "kept_failed $KEPT"
  chmod 0600 -- "$KEPT"
  if ! cmp -s -- "$TARGET" "$KEPT"; then
    rm -f -- "$KEPT"
    refuse "kept_unreadable $KEPT"
  fi
  prev_mode=$(stat -c %a -- "$TARGET")
  prev_mode=${prev_mode:-0600}
  if [[ $NAME == policy.json ]]; then
    target_mode=0644
  else
    target_mode=$prev_mode
  fi
  owner=$(stat -c %u:%g -- "$TARGET")
  TMP_TARGET=$(mktemp "$TARGET_DIR/.$NAME.XXXXXX")
  cat -- "$src" >"$TMP_TARGET"
  [[ "$(digest "$TMP_TARGET")" == "$sum" ]] || refuse "staged_changed $TARGET"
  chmod "$target_mode" -- "$TMP_TARGET"
  chown "$owner" -- "$TMP_TARGET"
  [[ -f $TARGET && ! -L $TARGET ]] || refuse "target_not_regular $TARGET"
  mv -T -- "$TMP_TARGET" "$TARGET"
  TMP_TARGET=
  if ! cmp -s -- "$src" "$TARGET"; then
    restore=$(mktemp "$TARGET_DIR/.$NAME.XXXXXX")
    TMP_TARGET=$restore
    cat -- "$KEPT" >"$restore"
    chmod "$prev_mode" -- "$restore"
    chown "$owner" -- "$restore"
    mv -T -- "$restore" "$TARGET"
    TMP_TARGET=
    fail "readback_failed $TARGET"
  fi
}

verify() { # <file>: ap policy check, exit 0
  timeout 60 ap policy check "$1" >/dev/null || refuse "verify_failed $TARGET"
}

# ---- the guard of the model lists (specs/ap/policy.md R26, R28) -------------------------------------------------
# The citations of a text on standard input, as words for `ap policy guard`: --request <key> and --eval-run <key>.
CITE_PY=$(
  cat <<'PY'
import re, sys

SEP = "[ \\t\\r\\n:=`'\"]+"
text = sys.stdin.read()
requests, eval_runs = [], []
for m in re.finditer(r"(?<![A-Za-z0-9._-])act-rq-[A-Za-z0-9._-]*[A-Za-z0-9]", text):
    if m.group(0) not in requests and len(m.group(0)) <= 120:
        requests.append(m.group(0))
for m in re.finditer(r"(?<![A-Za-z0-9_])eval_run(?:" + SEP + r"keys?)?" + SEP + r"(act-[A-Za-z0-9._-]*[A-Za-z0-9])", text):
    if m.group(1) not in eval_runs and len(m.group(1)) <= 120:
        eval_runs.append(m.group(1))
for k in requests[:20]:
    print("--request")
    print(k)
for k in eval_runs[:20]:
    print("--eval-run")
    print(k)
PY
)
# The pages of the units of this repository whose pull request is one of the numbers given (`ont search`), as text.
UNIT_PY=$(
  cat <<'PY'
import json, subprocess, sys

repo = sys.argv[1]
RENAMED = {
    "park-kyungchan/agent-platform": "park-kyungchan/lifecycle-platform",
    "park-kyungchan/education-platform": "park-kyungchan/academy-platform",
}
PAGE = ("objective", "interface", "invariants", "not_built", "notes", "use", "report", "verifier_questions")


def same(r):
    return isinstance(r, str) and RENAMED.get(r, r) == RENAMED.get(repo, repo)


def field(o, k):
    return (((o.get("head") or {}).get("fields") or {}).get(k) or {}).get("value")


for pr in sys.argv[2:]:
    query = {"object_type": "unit", "where": {"all": [{"eq": ["pull_request", int(pr)]}]}, "limit": 200}
    try:
        p = subprocess.run(["ont", "search"], input=json.dumps(query).encode(), capture_output=True, timeout=60)
        v = json.loads(p.stdout)
        objects = v["result"]["objects"] if p.returncode == 0 and v["status"] == "ok" else []
    except Exception:
        objects = []
    for o in objects if isinstance(objects, list) else []:
        if not isinstance(o, dict) or not same(field(o, "repository")):
            continue
        for k in PAGE:
            if isinstance(field(o, k), str):
                print(field(o, k))
        origin = field(o, "origin")
        if isinstance(origin, dict) and isinstance(origin.get("native_key"), str):
            print(origin["native_key"])
PY
)
GUARD_CODES='^(model_list_requires_owner_request|qualification_requires_eval_run)$'
GUARD_CODE=
run_guard() { # <ap policy guard words...>: 0 passes; else GUARD_CODE is the refusal's code, or empty
  local rc=0 err
  GUARD_CODE=
  err=$(timeout 60 ap policy guard "$@" 2>&1 >/dev/null) || rc=$?
  [[ $rc -ne 0 ]] || return 0
  if [[ $rc -eq 2 ]]; then
    GUARD_CODE=$(python3 -I -c 'import json, sys
try:
    c = json.loads(sys.argv[1])["error"]["code"]
    print(c if isinstance(c, str) else "")
except Exception:
    print("")' "$err")
  fi
  return 1
}
guard_lists() { # <commit> <staged file>: the installed target against the staged file
  local commit=$1 src=$2 text pages
  local range=() prs=() cite=()
  run_guard --base "$TARGET" --head "$src" && return 0
  [[ $GUARD_CODE =~ $GUARD_CODES ]] || refuse "guard_failed $commit"
  if [[ -n $REC_COMMIT && $REC_COMMIT != none ]]; then
    range=("$REC_COMMIT..$commit")
  elif g rev-parse --verify --quiet "$commit^1^{commit}" >/dev/null; then
    range=("$commit^1..$commit")
  else
    range=(-n 1 "$commit")
  fi
  text=$(g log --format=%B "${range[@]}") || refuse "history_unreadable $commit"
  mapfile -t prs < <(g log --format=%s "${range[@]}" | sed -nE 's/^Merge pull request #([1-9][0-9]{0,8}) from .*/\1/p')
  pages=
  if [[ ${#prs[@]} -gt 0 ]]; then
    pages=$(python3 -I -c "$UNIT_PY" "$REPOSITORY" "${prs[@]}") || pages=
  fi
  mapfile -t cite < <(printf '%s\n%s\n' "$text" "$pages" | python3 -I -c "$CITE_PY")
  run_guard --base "$TARGET" --head "$src" --verify-store "${cite[@]}" && return 0
  [[ $GUARD_CODE =~ $GUARD_CODES ]] || refuse "guard_failed $commit"
  refuse "$GUARD_CODE $commit"
}

# ---- the forms -------------------------------------------------------------------------------------------
do_install() {
  local commit=$1 src sum cur
  take_lock
  read_record
  prepare_repo
  # Same-commit mode healing for policy.json: when bytes match and mode drifted from 0644,
  # heal in place without requiring a forward commit; otherwise keep the not_forward refusal.
  if [[ $NAME == policy.json && -n $REC_COMMIT && $REC_COMMIT == "$commit" && ${#PAST_COMMITS[@]} -eq 0 ]]; then
    commit_known "$commit" || refuse "commit_unknown $commit"
    source_ok "$commit" || refuse "source_missing $commit:$SOURCE_REL"
    STAGE=$(mktemp -d "${TMPDIR:-/tmp}/etc-stage.XXXXXX")
    src=$STAGE/$NAME
    g cat-file blob "$commit:$SOURCE_REL" >"$src" || refuse "source_missing $commit:$SOURCE_REL"
    verify "$src"
    sum=$(digest "$src")
    target_checks
    cur=$(digest "$TARGET")
    if [[ $cur != "$sum" ]]; then
      if [[ -z $REC_SHA || $cur != "$REC_SHA" ]]; then
        refuse "target_changed $TARGET"
      fi
      refuse "not_forward $commit"
    fi
    if [[ "$(stat -c %a -- "$TARGET")" != 644 ]]; then
      [[ -f $TARGET && ! -L $TARGET ]] || refuse "target_not_regular $TARGET"
      chmod 0644 -- "$TARGET"
      [[ "$(stat -c %a -- "$TARGET")" == 644 ]] || fail "chmod_failed $TARGET"
      KEPT=none
      write_record "$commit" "$sum" || fail "record_failed $RECORD: the target holds the new bytes; the kept copy is $KEPT"
      printf 'installed %s %s kept %s\n' "$TARGET" "$sum" "$KEPT"
      return 0
    fi
    refuse "not_forward $commit"
  fi
  accepted_chain "$commit"
  source_ok "$commit" || refuse "source_missing $commit:$SOURCE_REL"
  STAGE=$(mktemp -d "${TMPDIR:-/tmp}/etc-stage.XXXXXX")
  src=$STAGE/$NAME
  g cat-file blob "$commit:$SOURCE_REL" >"$src" || refuse "source_missing $commit:$SOURCE_REL"
  verify "$src"
  sum=$(digest "$src")
  target_checks
  cur=$(digest "$TARGET")
  if [[ $cur != "$sum" && ( -z $REC_SHA || $cur != "$REC_SHA" ) ]]; then
    refuse "target_changed $TARGET"
  fi
  guard_lists "$commit" "$src"
  # The target already holds the bytes: no write and no kept copy; heal drifted policy.json mode to 0644.
  KEPT=none
  if [[ $cur != "$sum" ]]; then
    put_bytes "$src" "$sum"
  elif [[ $NAME == policy.json && "$(stat -c %a -- "$TARGET")" != 644 ]]; then
    [[ -f $TARGET && ! -L $TARGET ]] || refuse "target_not_regular $TARGET"
    chmod 0644 -- "$TARGET"
    [[ "$(stat -c %a -- "$TARGET")" == 644 ]] || fail "chmod_failed $TARGET"
  fi
  write_record "$commit" "$sum" || fail "record_failed $RECORD: the target holds the new bytes; the kept copy is $KEPT"
  printf 'installed %s %s kept %s\n' "$TARGET" "$sum" "$KEPT"
}

do_check() {
  local commit=${1:-} src
  take_lock
  prepare_repo
  if [[ -z $commit ]]; then
    commit=$(g rev-parse --verify --quiet 'HEAD^{commit}') || refuse "commit_unknown HEAD"
  fi
  commit_known "$commit" || refuse "commit_unknown $commit"
  source_ok "$commit" || refuse "source_missing $commit:$SOURCE_REL"
  STAGE=$(mktemp -d "${TMPDIR:-/tmp}/etc-stage.XXXXXX")
  src=$STAGE/$NAME
  g cat-file blob "$commit:$SOURCE_REL" >"$src" || refuse "source_missing $commit:$SOURCE_REL"
  if [[ -f $TARGET && ! -L $TARGET ]] && cmp -s -- "$src" "$TARGET"; then
    if [[ $NAME != policy.json || "$(stat -c %a -- "$TARGET")" == 644 ]]; then
      echo same
      return 0
    fi
  fi
  echo "differs $TARGET"
  return 1
}

do_rollback() {
  local kept=$1 dir base sum sum_after
  take_lock
  read_record
  dir=$(dirname -- "$kept")
  base=$(basename -- "$kept")
  [[ $base =~ ^policy\.json\.before-[0-9]{8}T[0-9]{6}Z$ ]] || refuse "kept_invalid $kept"
  [[ $dir == "$TARGET_DIR" || $dir == "$BACKUP_DIR" ]] || refuse "kept_invalid $kept"
  plain_dir "$dir" || refuse "target_not_regular $kept"
  [[ -f $kept && ! -L $kept ]] || refuse "target_not_regular $kept"
  target_checks
  sum=$(digest "$kept")
  verify "$kept"
  sum_after=$(digest "$kept")
  [[ $sum == "$sum_after" ]] || refuse "kept_changed $kept"
  put_bytes "$kept" "$sum"
  write_record "${REC_COMMIT:-none}" "$sum" || fail "record_failed $RECORD: the target holds the kept bytes; the kept copy is $KEPT"
  printf 'installed %s %s kept %s\n' "$TARGET" "$sum" "$KEPT"
}

case ${1:-} in
  install)
    shift
    [[ $# -ge 1 ]] || usage
    commit=$1
    shift
    is_commit "$commit" || usage
    while [[ $# -gt 0 ]]; do
      [[ $1 == --past && $# -ge 2 ]] || usage
      pair=$2
      shift 2
      pc=${pair%%:*}
      reason=${pair#*:}
      is_commit "$pc" && [[ $pair == *:* && -n $reason && ${#reason} -le 200 ]] || usage
      [[ $reason != *[[:cntrl:]]* ]] || usage
      PAST_COMMITS+=("$pc")
      PAST_REASONS+=("$reason")
    done
    do_install "$commit"
    ;;
  check)
    shift
    [[ $# -le 1 ]] || usage
    [[ $# -eq 0 ]] || is_commit "$1" || usage
    do_check "${1:-}"
    ;;
  rollback)
    shift
    [[ $# -eq 1 ]] || usage
    do_rollback "$1"
    ;;
  *) usage ;;
esac
