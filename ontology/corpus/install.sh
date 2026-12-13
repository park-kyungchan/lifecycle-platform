#!/usr/bin/env bash
# Plan or install the corpus Ontology domain store (/var/lib/ontology-platform/ont/corpus, or $CORPUS_STORE).
#
# Usage:
#   ontology/corpus/install.sh --plan [--commit <sha>] [--from <checkout>] [--file [<path>]] [--markdown]
#   ontology/corpus/install.sh --commit <sha> --accepted-by <request> --plan-sha256 <digest> [--from <checkout>]
#   ontology/corpus/install.sh --file [<path>] --accepted-by <request> --plan-sha256 <digest>
#     (--file is permitted only when CORPUS_STORE points to a directory other than /var/lib/ontology-platform/ont/corpus)
set -euo pipefail
unset ONT_ROLE

ont_bin="${ONT:-ont}"
default_store="/var/lib/ontology-platform/ont/corpus"
store="${CORPUS_STORE:-$default_store}"
repo_root=$(cd -- "$(dirname -- "$(realpath "$0")")/../.." && pwd -P)
schema_rel="ontology/corpus.schema.json"
roles_rel="ontology/corpus/roles.json"

usage() {
  cat >&2 <<'EOF'
usage:
  install.sh --plan [--commit <sha>] [--from <checkout>] [--file [<path>]] [--markdown]
  install.sh --commit <sha> --accepted-by <request> --plan-sha256 <digest> [--from <checkout>]
  install.sh --file [<path>] --accepted-by <request> --plan-sha256 <digest>
EOF
  exit 2
}

mode=""
commit=""
from_checkout="$repo_root"
use_file=0
file_path=""
accepted_by=""
plan_sha256=""
markdown=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --plan)
      [ -z "$mode" ] || usage
      mode="plan"
      shift
      ;;
    --commit)
      [ "$#" -ge 2 ] && [ -n "$2" ] || usage
      [ -z "$commit" ] || usage
      commit="$2"
      shift 2
      ;;
    --from)
      [ "$#" -ge 2 ] && [ -n "$2" ] || usage
      from_checkout="$2"
      shift 2
      ;;
    --file)
      [ "$use_file" -eq 0 ] || usage
      use_file=1
      if [ "$#" -ge 2 ] && [[ "$2" != --* ]]; then
        file_path="$2"
        shift 2
      else
        file_path="$repo_root/$schema_rel"
        shift
      fi
      ;;
    --accepted-by)
      [ "$#" -ge 2 ] && [ -n "$2" ] || usage
      [ -z "$accepted_by" ] || usage
      accepted_by="$2"
      shift 2
      ;;
    --plan-sha256)
      [ "$#" -ge 2 ] && [ -n "$2" ] || usage
      [ -z "$plan_sha256" ] || usage
      plan_sha256="$2"
      shift 2
      ;;
    --markdown)
      markdown=1
      shift
      ;;
    *)
      usage
      ;;
  esac
done

if [ -z "$mode" ]; then
  mode="install"
fi

if [ -n "$commit" ] && [ "$use_file" -eq 1 ]; then
  echo "install.sh: --commit and --file are mutually exclusive" >&2
  exit 2
fi

work_tmp=$(mktemp -d)
created_store=0
cleanup() {
  rm -rf -- "$work_tmp"
  if [ "$created_store" -eq 1 ] && [ -d "$store" ]; then
    rm -rf -- "$store"
  fi
}
trap cleanup EXIT

is_default_store() {
  python3 -I -B - "$1" "$default_store" <<'PY'
import os, sys
target, default = sys.argv[1], sys.argv[2]
norm_target = os.path.normpath(os.path.abspath(target))
norm_default = os.path.normpath(os.path.abspath(default))
if norm_target == norm_default:
    sys.exit(0)
if os.path.lexists(target) and os.path.realpath(target) == norm_default:
    sys.exit(0)
sys.exit(1)
PY
}

plan_against_store() {
  local candidate="$1"
  local extra_flag="${2:-}"
  local target_dir="$store"
  if [ ! -e "$store" ] && [ ! -L "$store" ]; then
    target_dir="$work_tmp/empty-store"
    mkdir -m 0700 -p "$target_dir"
  fi
  if [ -n "$extra_flag" ]; then
    "$ont_bin" --sql-store "$target_dir" schema plan "$candidate" "$extra_flag"
  else
    "$ont_bin" --sql-store "$target_dir" schema plan "$candidate"
  fi
}

if [ "$mode" = "plan" ]; then
  if [ -n "$accepted_by" ] || [ -n "$plan_sha256" ]; then
    usage
  fi
  candidate="$repo_root/$schema_rel"
  if [ -n "$commit" ]; then
    if [[ ! "$commit" =~ ^[0-9a-f]{40}$ ]]; then
      echo "install.sh: --commit must be 40 lowercase hex characters" >&2
      exit 2
    fi
    candidate="$work_tmp/corpus.schema.json"
    git -C "$from_checkout" show "${commit}:${schema_rel}" > "$candidate" || exit 2
  elif [ "$use_file" -eq 1 ]; then
    candidate="$file_path"
  fi
  if [ "$markdown" -eq 1 ]; then
    plan_against_store "$candidate" --markdown
  else
    plan_against_store "$candidate"
  fi
  exit 0
fi

# Install mode: requires (--commit <sha> or --file), --accepted-by, --plan-sha256.
if [ "$markdown" -eq 1 ]; then
  usage
fi
if [ -z "$commit" ] && [ "$use_file" -eq 0 ]; then
  usage
fi
if [ -z "$accepted_by" ] || [ -z "$plan_sha256" ]; then
  usage
fi
if [[ ! "$plan_sha256" =~ ^[0-9a-f]{64}$ ]]; then
  echo "install.sh: --plan-sha256 must be 64 lowercase hex characters" >&2
  exit 2
fi

roles_src="$repo_root/$roles_rel"
if [ "$use_file" -eq 1 ]; then
  if [ -z "${CORPUS_STORE:-}" ] || is_default_store "$store"; then
    echo "install.sh: --file is not allowed on $default_store" >&2
    exit 2
  fi
  if [ ! -f "$file_path" ] || [ ! -r "$file_path" ]; then
    echo "install.sh: unreadable schema file: $file_path" >&2
    exit 2
  fi
  if [ ! -f "$roles_src" ] || [ ! -r "$roles_src" ]; then
    echo "install.sh: unreadable roles file: $roles_src" >&2
    exit 2
  fi
  candidate="$file_path"
else
  if [[ ! "$commit" =~ ^[0-9a-f]{40}$ ]]; then
    echo "install.sh: --commit must be 40 lowercase hex characters" >&2
    exit 2
  fi
  if ! git -C "$from_checkout" merge-base --is-ancestor "$commit" refs/remotes/origin/main 2>/dev/null; then
    echo "install.sh: commit $commit is not an ancestor of refs/remotes/origin/main" >&2
    exit 2
  fi
  candidate="$work_tmp/corpus.schema.json"
  roles_src="$work_tmp/roles.json"
  git -C "$from_checkout" show "${commit}:${schema_rel}" > "$candidate" || exit 2
  git -C "$from_checkout" show "${commit}:${roles_rel}" > "$roles_src" || exit 2
fi

# Compute the plan before any write and verify its digest matches --plan-sha256.
set +e
plan_out=$(plan_against_store "$candidate")
plan_rc=$?
set -e
if [ "$plan_rc" -ne 0 ]; then
  printf '%s\n' "$plan_out" >&2
  exit 2
fi

got_digest=$(python3 -I -B - "$plan_out" <<'PY'
import json, sys
try:
    data = json.loads(sys.argv[1])
except ValueError as err:
    sys.stderr.write(f"install.sh: plan output is not JSON: {err}\n")
    sys.exit(2)
if data.get("status") != "ok" or not isinstance(data.get("plan_sha256"), str):
    sys.stderr.write(f"install.sh: plan did not answer ok: {sys.argv[1]}\n")
    sys.exit(2)
print(data["plan_sha256"])
PY
)

if [ "$got_digest" != "$plan_sha256" ]; then
  echo "install.sh: plan_sha256 mismatch: expected $plan_sha256, got $got_digest" >&2
  exit 2
fi

# Create store directory (0700) if absent, install roles.json (0600), and install schema.
if [ ! -e "$store" ] && [ ! -L "$store" ]; then
  mkdir -p -- "$(dirname -- "$store")"
  mkdir -m 0700 -- "$store"
  created_store=1
else
  chmod 0700 -- "$store"
fi

roles_tmp=$(mktemp "$store/.roles.json.XXXXXXXX")
cp -- "$roles_src" "$roles_tmp"
chmod 0600 -- "$roles_tmp"
mv -f -- "$roles_tmp" "$store/roles.json"

if [ "$use_file" -eq 1 ]; then
  inst_out=$("$ont_bin" --sql-store "$store" schema install "$candidate" --accepted-by "$accepted_by")
else
  inst_out=$("$ont_bin" --sql-store "$store" schema install --from "$from_checkout" --commit "$commit" --path "$schema_rel" --accepted-by "$accepted_by")
fi

python3 -I -B - "$inst_out" "$plan_sha256" <<'PY'
import json, sys
data = json.loads(sys.argv[1])
expected = sys.argv[2]
if data.get("status") != "ok":
    sys.stderr.write(f"install.sh: install failed: {sys.argv[1]}\n")
    sys.exit(1)
got = (data.get("result") or {}).get("plan_sha256")
if got != expected:
    sys.stderr.write(f"install.sh: installed plan_sha256 {got} != {expected}\n")
    sys.exit(1)
PY

created_store=0
printf '%s\n' "$inst_out"
