#!/usr/bin/env bash
# Check whether HEAD (or its second parent when HEAD is a two-parent merge with identical tree)
# already has a passed `rust` check of GitHub Actions, unless cache-relevant inputs changed.
# Prints one line: `checked <sha>` or `not_checked <reason>`.
set -euo pipefail

if [ "$#" -ne 0 ]; then
  echo "usage: ci/tree-checked.sh" >&2
  exit 2
fi

repo=${GITHUB_REPOSITORY:-}
if [ -z "$repo" ] || [[ ! "$repo" =~ ^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$ ]]; then
  echo "not_checked missing_repository"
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

# A newest successful `rust` check on a sha counts only when its workflow run is a push of main
# or of train/** (that run tested the tree of the sha itself); a pull request's run tested
# refs/pull/<n>/merge, whose tree can differ (specs/ap/ci.md#R1).
# Returns 0 passed, 1 not passed, 2 read failed.
sha_passed_rust() {
  local sha="$1"
  local body suite runs lint rc=0
  if ! body=$(timeout 30 gh api "repos/${repo}/commits/${sha}/check-runs?check_name=rust&filter=latest" 2>/dev/null); then
    return 2
  fi
  suite=$(python3 -I -B -c '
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
        if type(app["id"]) is not int or app["id"] != 15368:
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
# A rust check not yet completed (a rerun in progress) is the newest one: nothing passed yet.
if any(run.get("status") != "completed" for _, run in matching):
    sys.exit(1)

_, latest = max(matching, key=lambda item: item[0])
if latest.get("conclusion") != "success":
    sys.exit(1)
suite = latest.get("check_suite")
sid = suite.get("id") if isinstance(suite, dict) else None
if type(sid) is not int or sid <= 0:
    sys.exit(2)
print(sid)
' <<< "$body") || rc=$?
  [ "$rc" -eq 0 ] || return "$rc"
  if ! runs=$(timeout 30 gh api "repos/${repo}/actions/runs?check_suite_id=${suite}" 2>/dev/null); then
    return 2
  fi
  rc=0
  python3 -I -B -c '
import json, sys

sha, suite = sys.argv[1], int(sys.argv[2])
try:
    data = json.load(sys.stdin)
except Exception:
    sys.exit(2)
if not isinstance(data, dict):
    sys.exit(2)
total = data.get("total_count")
runs = data.get("workflow_runs")
if isinstance(total, bool) or not isinstance(total, int) or not isinstance(runs, list):
    sys.exit(2)
if total != 1 or len(runs) != 1 or not isinstance(runs[0], dict):
    sys.exit(1)
run = runs[0]
sid = run.get("check_suite_id")
branch = run.get("head_branch")
if (
    type(sid) is int
    and sid == suite
    and run.get("event") == "push"
    and isinstance(branch, str)
    and (branch == "main" or branch.startswith("train/"))
    and run.get("head_sha") == sha
):
    sys.exit(0)
sys.exit(1)
' "$sha" "$suite" <<< "$runs" || rc=$?
  [ "$rc" -eq 0 ] || return "$rc"
  # The push run must have tested the tree itself: a run that skipped by this script has no
  # successful `lint` (lint runs whenever scope did not skip the tree), so a skip is never
  # evidence for another skip (specs/ap/ci.md#R1).
  if ! lint=$(timeout 30 gh api "repos/${repo}/check-suites/${suite}/check-runs?check_name=lint&filter=latest" 2>/dev/null); then
    return 2
  fi
  python3 -I -B -c '
import json, sys

suite = int(sys.argv[1])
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
    if not isinstance(run, dict) or run.get("name") != "lint":
        continue
    app = run.get("app")
    if not isinstance(app, dict) or type(app.get("id")) is not int or app["id"] != 15368:
        continue
    cs = run.get("check_suite")
    sid = cs.get("id") if isinstance(cs, dict) else None
    if type(sid) is not int or sid != suite:
        continue
    try:
        rid = int(run.get("id") or 0)
    except (TypeError, ValueError):
        rid = 0
    matching.append(((str(run.get("completed_at") or ""), str(run.get("started_at") or ""), rid, idx), run))
if not matching:
    sys.exit(1)
# A lint not yet completed (a rerun in progress) is the newest one: nothing passed yet.
if any(run.get("status") != "completed" for _, run in matching):
    sys.exit(1)
_, latest = max(matching, key=lambda item: item[0])
if latest.get("conclusion") == "success":
    sys.exit(0)
sys.exit(1)
' "$suite" <<< "$lint"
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
