#!/usr/bin/env bash
# Check whether HEAD (or its second parent when HEAD is a two-parent merge with identical tree)
# already has a passed `rust` check of GitHub Actions, unless cache-relevant inputs changed.
# With two arguments, a head commit of a pull request and the tree of the commit this run checked out (both
# 40-hex), skip only when the evidence is keyed by that tested tree (specs/ap/ci.md#R1, R11): every non-skipped
# `rust` check run of GitHub Actions of the head that started last (ordered by `started_at`, ties judged together)
# completed `success`, and the chosen one holds exactly one notice titled `tested-tree` whose message is that tree
# (the aggregate `rust` annotates its own check run). No cache exemption and no second-parent rule.
# Prints one line: `checked <sha>` (`checked <head> <rust check run id> <tree>` in the head form) or `not_checked <reason>`.
set -euo pipefail

target=
tested_tree=
if [ "$#" -ne 0 ] && { [ "$#" -ne 2 ] || ! [[ "$1" =~ ^[0-9a-f]{40}$ && "$2" =~ ^[0-9a-f]{40}$ ]]; }; then
  echo "usage: ci/tree-checked.sh [<40-hex head commit> <40-hex tested tree>]" >&2
  exit 2
fi
if [ "$#" -eq 2 ]; then
  target=$1
  tested_tree=$2
fi

repo=${GITHUB_REPOSITORY:-}
if [ -z "$repo" ] || [[ ! "$repo" =~ ^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$ ]]; then
  echo "not_checked missing_repository"
  exit 0
fi

if [ -n "$target" ]; then
  # The head form: skip only on proof read in this run. Every run of the head is listed (`filter=all`, a newer
  # skipped run must not hide an earlier success); any error, empty or malformed answer, a list one page cannot
  # hold, or any doubt is `not_checked` and the suite runs.
  py=$(cat <<'PY'
import json, re, sys
from datetime import datetime
from fractions import Fraction

mode = sys.argv[1]
want = sys.argv[2]
NOT_PASSED, DOUBT = 1, 2


def die(code):
    sys.exit(code)


try:
    data = json.load(sys.stdin)
except Exception:
    die(DOUBT)


def parse_time(value):
    """An RFC 3339 UTC time (`...Z`) as a comparable value; anything else is a doubt."""
    m = re.fullmatch(r"(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d+))?Z", value) if isinstance(value, str) else None
    if not m:
        die(DOUBT)
    try:
        moment = datetime(*(int(m.group(i)) for i in range(1, 7)))
    except ValueError:
        die(DOUBT)
    frac = m.group(7)
    return (moment, Fraction(int(frac), 10 ** len(frac)) if frac else Fraction(0))


def positive_int(value):
    if isinstance(value, bool) or not isinstance(value, int) or value <= 0:
        die(DOUBT)
    return value


def run_list():
    if not isinstance(data, dict):
        die(DOUBT)
    runs = data.get("check_runs")
    total = data.get("total_count")
    if not isinstance(runs, list) or isinstance(total, bool) or not isinstance(total, int):
        die(DOUBT)
    # One page of at most 100; the count must be exactly the runs returned (no hidden page, no invented run).
    if len(runs) > 100 or total != len(runs):
        die(DOUBT)
    if not all(isinstance(run, dict) for run in runs):
        die(DOUBT)
    return runs


def of_actions(run, name):
    """Whether the run is the named run of GitHub Actions (app id 15368). A run of that name whose app cannot be
    read is a doubt, never silently dropped; a run of another app is ignored."""
    if run.get("name") != name:
        return False
    app = run.get("app")
    if not isinstance(app, dict):
        die(DOUBT)
    app_id = app.get("id")
    if isinstance(app_id, bool) or not isinstance(app_id, int):
        die(DOUBT)
    return app_id == 15368


def success_on(run, head):
    return run.get("status") == "completed" and run.get("conclusion") == "success" and run.get("head_sha") == head


if mode == "runs":
    # A run that concluded skipped (a draft event) is no evidence either way. Of the others the newest start
    # decides, and every run tied at the newest start must be a completed success (specs/ap/merge.md#R7).
    evidence = []
    for run in run_list():
        if not of_actions(run, "rust"):
            continue
        if run.get("status") == "completed" and run.get("conclusion") == "skipped":
            continue
        positive_int(run.get("id"))
        evidence.append((parse_time(run.get("started_at")), run))
    if not evidence:
        die(NOT_PASSED)
    newest = max(start for start, _ in evidence)
    tied = [run for start, run in evidence if start == newest]
    if not all(success_on(run, want) for run in tied):
        die(NOT_PASSED)
    print(max(run["id"] for run in tied))
elif mode == "annotations":
    # A job holds at most 50 annotations; a list of more than 49 may be cut, and a non-list or a member that is no
    # object is malformed.
    if not isinstance(data, list) or len(data) > 49 or not all(isinstance(a, dict) for a in data):
        die(DOUBT)
    notes = [a for a in data if a.get("title") == "tested-tree"]
    if len(notes) != 1 or notes[0].get("annotation_level") != "notice" or notes[0].get("message") != want:
        die(NOT_PASSED)
else:
    die(DOUBT)
PY
)
  settle() {
    case "$1" in
      0) return 0 ;;
      1) echo "not_checked not_passed" ;;
      *) echo "not_checked read_failed" ;;
    esac
    exit 0
  }
  read_api() {
    # One read of the hosting service: an error or an empty answer is a doubt.
    body=$(timeout 30 gh api "$1" 2>/dev/null) || settle 2
    [ -n "$body" ] || settle 2
  }
  rc=0
  read_api "repos/${repo}/commits/${target}/check-runs?check_name=rust&filter=all&per_page=100"
  rust_id=$(python3 -I -B -c "$py" runs "$target" <<< "$body") || rc=$?
  settle "$rc"
  # The evidence is on the check run that concluded the attempt (reruns of a workflow run share one check suite).
  read_api "repos/${repo}/check-runs/${rust_id}/annotations?per_page=100"
  python3 -I -B -c "$py" annotations "$tested_tree" <<< "$body" || rc=$?
  settle "$rc"
  echo "checked $target $rust_id $tested_tree"
  exit 0
fi

head_sha=$(git -c core.hooksPath=/dev/null -c core.fsmonitor=false rev-parse --verify HEAD 2>/dev/null || true)
if ! [[ "$head_sha" =~ ^[0-9a-f]{40}$ ]]; then
  echo "not_checked missing_head"
  exit 0
fi

# Cache exemptions (specs/ap/ci.md#R1): run in full if HEAD^1..HEAD cannot be diffed or changed
# Cargo.lock, rust-toolchain.toml, engine/, any Cargo.toml, or .cargo/.
base_sha=$(git -c core.hooksPath=/dev/null -c core.fsmonitor=false rev-parse --verify "${head_sha}^1" 2>/dev/null || true)
if ! [[ "$base_sha" =~ ^[0-9a-f]{40}$ ]] || ! git -c core.hooksPath=/dev/null -c core.fsmonitor=false cat-file -e "${base_sha}^{commit}" 2>/dev/null; then
  echo "not_checked missing_base"
  exit 0
fi

if ! changed=$(git -c core.hooksPath=/dev/null -c core.fsmonitor=false -c core.quotePath=false diff --no-renames --name-only "$base_sha" "$head_sha" 2>/dev/null); then
  echo "not_checked diff_failed"
  exit 0
fi

while IFS= read -r path; do
  [ -n "$path" ] || continue
  case "$path" in
    Cargo.lock|rust-toolchain.toml|engine|engine/*|Cargo.toml|*/Cargo.toml|.cargo|.cargo/*)
      echo "not_checked cache_exempt"
      exit 0
      ;;
  esac
done <<< "$changed"

sha_passed_rust() {
  local sha="$1"
  local body
  if ! body=$(timeout 30 gh api "repos/${repo}/commits/${sha}/check-runs?check_name=rust&filter=latest" 2>/dev/null); then
    return 2
  fi
  python3 -I -B -c '
import json, sys

try:
    data = json.load(sys.stdin)
except Exception:
    sys.exit(2)
if not isinstance(data, dict):
    sys.exit(2)
runs = data.get("check_runs")
if not isinstance(runs, list):
    sys.exit(2)

matching = []
for idx, run in enumerate(runs):
    if not isinstance(run, dict):
        continue
    if run.get("name") != "rust":
        continue
    app = run.get("app")
    if not isinstance(app, dict):
        continue
    if "id" in app and app["id"] is not None:
        if app["id"] != 15368:
            continue
    elif app.get("slug") != "github-actions":
        continue
    try:
        rid = int(run.get("id") or 0)
    except (TypeError, ValueError):
        rid = 0
    key = (
        str(run.get("completed_at") or ""),
        str(run.get("started_at") or ""),
        rid,
        idx,
    )
    matching.append((key, run))

if not matching:
    sys.exit(1)

_, latest = max(matching, key=lambda item: item[0])
if latest.get("status") == "completed" and latest.get("conclusion") == "success":
    sys.exit(0)
sys.exit(1)
' <<< "$body"
}

rc=0
sha_passed_rust "$head_sha" || rc=$?
if [ "$rc" -eq 0 ]; then
  echo "checked $head_sha"
  exit 0
elif [ "$rc" -eq 2 ]; then
  echo "not_checked read_failed"
  exit 0
fi

parents=$(git -c core.hooksPath=/dev/null -c core.fsmonitor=false show -s --format=%P "$head_sha" 2>/dev/null || true)
read -r p1 p2 extra <<<"$parents" || true
if [ -n "${p1:-}" ] && [ -n "${p2:-}" ] && [ -z "${extra:-}" ]; then
  if ! git -c core.hooksPath=/dev/null -c core.fsmonitor=false cat-file -e "${p2}^{commit}" 2>/dev/null; then
    echo "not_checked missing_parent2"
    exit 0
  fi
  head_tree=$(git -c core.hooksPath=/dev/null -c core.fsmonitor=false rev-parse "${head_sha}^{tree}" 2>/dev/null || true)
  p2_tree=$(git -c core.hooksPath=/dev/null -c core.fsmonitor=false rev-parse "${p2}^{tree}" 2>/dev/null || true)
  if [ -n "$head_tree" ] && [ "$head_tree" = "$p2_tree" ]; then
    rc2=0
    sha_passed_rust "$p2" || rc2=$?
    if [ "$rc2" -eq 0 ]; then
      echo "checked $p2"
      exit 0
    elif [ "$rc2" -eq 2 ]; then
      echo "not_checked read_failed"
      exit 0
    else
      echo "not_checked parent_not_passed"
      exit 0
    fi
  fi
  echo "not_checked tree_differs"
  exit 0
fi

echo "not_checked not_passed"
exit 0
