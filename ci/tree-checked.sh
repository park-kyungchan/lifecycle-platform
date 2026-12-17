#!/usr/bin/env bash
# Check whether HEAD (or its second parent when HEAD is a two-parent merge with identical tree)
# already has a passed `rust` check of GitHub Actions, unless cache-relevant inputs changed.
# With one argument, a 40-hex commit (the head of a pull request), check that commit alone: the newest
# `rust` check run of GitHub Actions of that head that did not conclude `skipped` (ordered by `started_at`,
# then id) must be a completed `success` read in this run; no cache exemption and no second-parent rule apply (specs/ap/ci.md#R1).
# Prints one line: `checked <sha>` (`checked <sha> <check run id>` in the head form) or `not_checked <reason>`.
set -euo pipefail

target=
if [ "$#" -gt 1 ] || { [ "$#" -eq 1 ] && ! [[ "$1" =~ ^[0-9a-f]{40}$ ]]; }; then
  echo "usage: ci/tree-checked.sh [<40-hex commit>]" >&2
  exit 2
fi
if [ "$#" -eq 1 ]; then
  target=$1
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
  out=
  rc=0
  if body=$(timeout 30 gh api "repos/${repo}/commits/${target}/check-runs?check_name=rust&filter=all&per_page=100" 2>/dev/null) \
    && [ -n "$body" ]; then
    out=$(python3 -I -B -c '
import json, sys

target = sys.argv[1]
try:
    data = json.load(sys.stdin)
except Exception:
    sys.exit(2)
if not isinstance(data, dict):
    sys.exit(2)
runs = data.get("check_runs")
if not isinstance(runs, list):
    sys.exit(2)
total = data.get("total_count")
if isinstance(total, int) and total > len(runs):
    sys.exit(2)

matching = []
for idx, run in enumerate(runs):
    if not isinstance(run, dict) or run.get("name") != "rust":
        continue
    app = run.get("app")
    if not isinstance(app, dict):
        continue
    if "id" in app and app["id"] is not None:
        if app["id"] != 15368:
            continue
    elif app.get("slug") != "github-actions":
        continue
    # A run that concluded skipped (a draft event) is no evidence either way. A run not yet completed
    # that started last is the newest evidence and is not a pass.
    if run.get("status") == "completed" and run.get("conclusion") == "skipped":
        continue
    rid = run.get("id")
    if isinstance(rid, bool) or not isinstance(rid, int) or rid <= 0:
        sys.exit(2)
    # The newest run is the one that started last (specs/ap/merge.md#R7, crates/ap/src/gate.rs), then the higher
    # id; a run that has no start time cannot be ordered, so it is a doubt.
    started = run.get("started_at")
    if not isinstance(started, str) or not started:
        sys.exit(2)
    matching.append(((started, rid), run))

if not matching:
    sys.exit(1)
latest = max(matching, key=lambda item: item[0])[1]
if latest.get("status") == "completed" and latest.get("conclusion") == "success" and latest.get("head_sha") == target:
    print(latest["id"])
    sys.exit(0)
sys.exit(1)
' "$target" <<< "$body") || rc=$?
  else
    rc=2
  fi
  case "$rc" in
    0) echo "checked $target $out" ;;
    1) echo "not_checked not_passed" ;;
    *) echo "not_checked read_failed" ;;
  esac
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
