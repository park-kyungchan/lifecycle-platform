#!/bin/bash
# Install, check or roll back the `ont` binary. No schema is installed and
# no index is run here; install prints those commands for the host step.
# The engine of a commit is engine/ of that commit (specs/ap/deliver.md R66,
# R67): `install <commit>` builds engine/ of that commit of the repository
# around it, named by the Git tree id of engine/. It fetches nothing and makes
# no ancestor test: the review that accepted the commit accepted its engine.
# `install <commit> --file <path> <sha256>` takes a binary that delivery verified
# (specs/ap/deliver.md R89) and builds nothing; every later step is the same.
set -euo pipefail

# Never let the caller redirect git away from the checkout named by -C.
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR

REAL_BIN_DIR=/usr/local/bin
REAL_STATE_DIR=/var/lib/ontology-platform
CARGO_LOCK=/var/lib/agent-platform/build.lock
SCRIPT_PATH=$(cd -- "$(dirname -- "$0")" && pwd -P)/$(basename -- "$0")
# Every Git command runs at the repository's top level, never from engine/.
REPO_ROOT=$(git -C "$(dirname -- "$SCRIPT_PATH")" rev-parse --show-toplevel 2>/dev/null) || REPO_ROOT=""

BIN_DIR=${ONT_INSTALL_BIN_DIR:-$REAL_BIN_DIR}
STATE_DIR=${ONT_INSTALL_STATE_DIR:-$REAL_STATE_DIR}
# Strip one trailing slash for the equality guard below.
BIN_DIR=${BIN_DIR%/}
STATE_DIR=${STATE_DIR%/}
[ -n "$BIN_DIR" ] || BIN_DIR=/
[ -n "$STATE_DIR" ] || STATE_DIR=/

DRY_RUN=0
ARGS=()
for arg in "$@"; do
  if [ "$arg" = "--dry-run" ]; then
    DRY_RUN=1
  else
    ARGS+=("$arg")
  fi
done
set -- ${ARGS[@]+"${ARGS[@]}"}

refuse() {
  printf 'refused: %s\n' "$1" >&2
  exit 2
}

# Test overrides are accepted only together, under the test flag, and
# never pointing at the real directories.
if [ "${ONT_INSTALL_TEST:-}" != "1" ]; then
  if [ -n "${ONT_INSTALL_BIN_DIR:-}" ] || [ -n "${ONT_INSTALL_STATE_DIR:-}" ] || [ -n "${ONT_INSTALL_PREBUILT:-}" ] || [ -n "${ONT_INSTALL_TEST_TRUST:-}" ]; then
    refuse "ONT_INSTALL_BIN_DIR, ONT_INSTALL_STATE_DIR, ONT_INSTALL_PREBUILT and ONT_INSTALL_TEST_TRUST require ONT_INSTALL_TEST=1"
  fi
else
  if [ "$(realpath -m -- "$BIN_DIR")" = "$(realpath -m -- "$REAL_BIN_DIR")" ] || [ "$(realpath -m -- "$STATE_DIR")" = "$(realpath -m -- "$REAL_STATE_DIR")" ]; then
    refuse "test install directories must not equal the real directories"
  fi
fi
if [ "$(id -u)" -ne 0 ] && [ "${ONT_INSTALL_TEST:-}" != "1" ]; then
  refuse "must run as uid 0"
fi

BIN_PATH=$BIN_DIR/ont
STORE_DIR=$STATE_DIR/ont
INSTALL_DIR=$STATE_DIR/install
INSTALLED_JSON=$INSTALL_DIR/installed.json
# The build base: only root (or the running test account) can write any
# component of its path, so no other account can give Cargo a configuration.
BUILD_BASE=$STATE_DIR/build
BUILD_TMP=""

CLEANUP_BUILD=""
CLEANUP_BIN=""
cleanup() {
  [ -z "$CLEANUP_BIN" ] || rm -f -- "$CLEANUP_BIN"
  [ -z "$CLEANUP_BUILD" ] || rm -rf -- "$CLEANUP_BUILD"
  return 0
}
trap cleanup EXIT

sha256_of() {
  sha256sum "$1" | awk '{print $1}'
}

json_field() {
  # $1 = file, $2 = key; prints the string value or empty.
  sed -n "s/.*\"$2\"[[:space:]]*:[[:space:]]*\"\([^\"]*\)\".*/\1/p" "$1" | head -n 1
}

now_utc() {
  date -u +%Y-%m-%dT%H:%M:%SZ
}

write_installed_json() {
  # $1 = commit, $2 = sha256, $3 = previous sha256 or empty
  local tmp prev
  tmp=$(mktemp "$INSTALL_DIR/.installed.json.XXXXXX") || return 1
  if [ -n "$3" ]; then
    prev="\"$3\""
  else
    prev=null
  fi
  printf '{"commit":"%s","sha256":"%s","installed_at":"%s","previous_sha256":%s}\n' \
    "$1" "$2" "$(now_utc)" "$prev" >"$tmp" || { rm -f -- "$tmp"; return 1; }
  chmod 0600 "$tmp" || { rm -f -- "$tmp"; return 1; }
  mv "$tmp" "$INSTALLED_JSON" || { rm -f -- "$tmp"; return 1; }
}

version_commit() {
  # Prints the third field of `ont <version> <commit>`, or empty.
  "$1" --version 2>/dev/null | awk 'NR==1 && $1=="ont" && NF==3 {print $3}'
}

state_write_failed() {
  # $1 = operation; $2 = install's previous sha256, when any.
  printf 'installed.json write failed; manual recovery commands:\n' >&2
  if [ "$1" = "rollback" ]; then
    # The previous copy is already restored. Repeating rollback records it.
    printf '%q rollback\n' "$SCRIPT_PATH" >&2
  elif [ -n "$2" ]; then
    printf 'install -m 0755 -- %q %q\n' "$INSTALL_DIR/ont.before-${2:0:12}" "$BIN_PATH" >&2
  else
    printf 'rm -f -- %q\n' "$BIN_PATH" >&2
  fi
  printf '# installed.json still describes the installation before this attempt; verify it before check or rollback\n' >&2
  exit 1
}

normalize_path() {
  # Collapses repeated slashes and strips trailing ones.
  local p=$1
  while [[ $p == *//* ]]; do p=${p//\/\//\/}; done
  while [[ $p == */ && $p != / ]]; do p=${p%/}; done
  printf '%s' "$p"
}

component_unsafe() {
  # $1 = an existing path that is not a symbolic link. Succeeds when it is
  # not a directory, is owned by another uid than 0 and the running one, or
  # is writable by group or other (a sticky directory counts as writable).
  local uid mode
  [ -d "$1" ] || return 0
  read -r uid mode < <(stat -c '%u %a' -- "$1") || return 0
  [[ $uid =~ ^[0-9]+$ && $mode =~ ^[0-7]+$ ]] || return 0
  [ "$uid" = 0 ] || [ "$uid" = "$EUID" ] || return 0
  (( (8#$mode & 8#1022) != 0 ))
}

deepest_unsafe_component() {
  # $1 = absolute normalized path, $2 = trusted test root or empty. Prints the
  # failing existing component nearest $1, or nothing. Each component is read
  # as it stands (never through a link); the trusted root and its ancestors
  # are not read; the walk stops at the first link and at the first
  # component that does not exist.
  local path=$1 trust=$2 rest p=/ part bad=""
  rest=${path#/}
  while :; do
    if [ -n "$trust" ] && { [ "$p" = / ] || [ "$p" = "$trust" ] || [[ $trust == "$p"/* ]]; }; then
      :
    elif [ -L "$p" ]; then
      # A path below a link resolves through it: read nothing further.
      bad=$p
      break
    elif [ ! -e "$p" ]; then
      break
    elif component_unsafe "$p"; then
      bad=$p
    fi
    [ -n "$rest" ] || break
    part=${rest%%/*}
    if [[ $rest == */* ]]; then rest=${rest#*/}; else rest=""; fi
    p=${p%/}/$part
  done
  printf '%s' "$bad"
}

make_build_dir() {
  # $1 = 1 for an install that builds. Sets BUILD_TMP to a new 0700 directory
  # under the build base, holding <base>/.lock until the script ends.
  local building=$1 base trust="" bad lock_status=0
  base=$(normalize_path "$BUILD_BASE")
  if [ "$building" = 1 ]; then
    [[ $base == /* ]] || refuse "build_dir_unsafe: $base"
    if [ -n "${ONT_INSTALL_TEST_TRUST:-}" ]; then
      trust=$(normalize_path "$ONT_INSTALL_TEST_TRUST")
      if ! [[ $trust == /* ]] || { [ "$trust" != / ] && ! [[ $base == "$trust"/* ]]; }; then
        refuse "ONT_INSTALL_TEST_TRUST must be a directory above the build base $base"
      fi
    fi
    bad=$(deepest_unsafe_component "$base" "$trust")
    [ -z "$bad" ] || refuse "build_dir_unsafe: $bad"
  fi
  if [ ! -d "$base" ]; then
    (umask 077 && mkdir -p -- "$base") || refuse "build_dir_unusable: $base"
  fi
  if [ "$building" = 1 ]; then
    bad=$(deepest_unsafe_component "$base" "$trust")
    [ -z "$bad" ] || refuse "build_dir_unsafe: $bad"
    [ -d "$base" ] && [ ! -L "$base" ] || refuse "build_dir_unusable: $base"
  fi
  # One install at a time owns the base; the lock is held to the end.
  [ ! -L "$base/.lock" ] || rm -f -- "$base/.lock"
  exec 9>>"$base/.lock" || refuse "build_dir_unusable: $base"
  flock -n 9 || lock_status=$?
  case $lock_status in
    0) ;;
    1) refuse "install_busy" ;;
    *) refuse "install_lock_failed: flock exited $lock_status" ;;
  esac
  # Leftovers of an install killed before its cleanup; a link is removed as
  # a link, nothing outside the base is touched.
  find "$base" -mindepth 1 -maxdepth 1 ! -name .lock -exec rm -rf -- {} + \
    || refuse "build_dir_unusable: $base"
  BUILD_TMP=$(mktemp -d "$base/install.XXXXXXXXXX") || refuse "build_dir_unusable: $base"
  CLEANUP_BUILD=$BUILD_TMP
  chmod 0700 "$BUILD_TMP"
}

do_install() {
  # $1 = commit; when $# is 3, $2 and $3 are a file that delivery verified and its sha256: then engine/ is not built.
  local commit=${1:-} use_file=0 file="" file_sha=""
  if [ $# -eq 3 ]; then
    use_file=1
    file=$2
    file_sha=$3
  fi
  [[ $commit =~ ^[0-9a-f]{40}$ ]] || refuse "commit must be 40 lowercase hex"
  if [ "$use_file" = 1 ]; then
    [ -n "$file" ] && [ -f "$file" ] && [ ! -L "$file" ] && [[ $file_sha =~ ^[0-9a-f]{64}$ ]] || refuse "invalid_file: $file"
  fi
  [ -n "$REPO_ROOT" ] || refuse "git_unavailable: the repository around the script has no top level"
  local commit_type
  commit_type=$(printf '%s\n' "$commit" | git -C "$REPO_ROOT" cat-file --batch-check='%(objecttype)' 2>/dev/null) \
    || refuse "git_unavailable: commit lookup failed"
  [ "$commit_type" = "commit" ] || refuse "commit_unknown: $commit is not a known commit in the checkout"
  # The engine's identity: the tree id of engine/ at the commit.
  local tree tree_type
  tree_type=$(printf '%s\n' "$commit:engine" | git -C "$REPO_ROOT" cat-file --batch-check='%(objecttype)' 2>/dev/null) \
    || refuse "git_unavailable: engine lookup failed"
  [ "$tree_type" = "tree" ] || refuse "engine_missing: $commit holds no engine/"
  tree=$(git -C "$REPO_ROOT" rev-parse --verify --quiet "$commit:engine" 2>/dev/null) || refuse "git_unavailable: engine lookup failed"
  [[ $tree =~ ^[0-9a-f]{40}$ ]] || refuse "git_unavailable: engine lookup failed"
  if [ "$DRY_RUN" = "1" ]; then
    printf 'dry-run: engine/ of %s is the tree %s; no fetch and no ancestor check\n' "$commit" "$tree"
    if [ "$use_file" = 1 ]; then
      printf 'dry-run: use the file %s when its sha256 is %s (build skipped)\n' "$file" "$file_sha"
    elif [ -n "${ONT_INSTALL_PREBUILT:-}" ]; then
      printf 'dry-run: create %s with mode 0700 when absent, take %s with flock -n, remove its other entries and make a new 0700 directory in it\n' "$BUILD_BASE" "$BUILD_BASE/.lock"
      printf 'dry-run: use prebuilt binary %s (build skipped)\n' "$ONT_INSTALL_PREBUILT"
    else
      printf 'dry-run: check build base %s (each existing component a directory, not a link, owned by uid 0 or the running uid, not writable by group or other), create it with mode 0700 when absent, take %s with flock -n, remove its other entries\n' "$BUILD_BASE" "$BUILD_BASE/.lock"
      printf 'dry-run: git -C %s archive %s engine | tar -x into a new 0700 directory under %s\n' "$REPO_ROOT" "$commit" "$BUILD_BASE"
      printf 'dry-run: flock %s cargo build --release -p ont --locked in engine/ (ONT_TREE_ID=%s, CARGO_TARGET_DIR under the new build directory, CARGO_BUILD_JOBS=2)\n' "$CARGO_LOCK" "$tree"
    fi
    printf 'dry-run: check the built binary prints ont <version> %s\n' "$tree"
    printf 'dry-run: create %s and %s with mode 0700\n' "$STORE_DIR" "$INSTALL_DIR"
    printf 'dry-run: keep any previous binary as %s/ont.before-<first 12 hex of its sha256>\n' "$INSTALL_DIR"
    printf 'dry-run: install -m 0755 the new binary as a temporary name in %s, then mv over %s\n' "$BIN_DIR" "$BIN_PATH"
    printf 'dry-run: write %s (commit %s) by temporary name and rename; remove the temporary build directory\n' "$INSTALLED_JSON" "$tree"
    return 0
  fi

  local tmp built tmp_bin=""
  if [ "$use_file" = 1 ]; then
    make_build_dir 1
  elif [ -n "${ONT_INSTALL_PREBUILT:-}" ]; then
    make_build_dir 0
  else
    make_build_dir 1
  fi
  tmp=$BUILD_TMP
  if [ "$use_file" = 1 ]; then
    built=$tmp/ont
    install -m 0755 -- "$file" "$built"
    [ "$(sha256_of "$built")" = "$file_sha" ] || refuse "file_digest_differs: $file"
  elif [ -n "${ONT_INSTALL_PREBUILT:-}" ]; then
    [ -f "$ONT_INSTALL_PREBUILT" ] || refuse "prebuilt binary not found: $ONT_INSTALL_PREBUILT"
    built=$ONT_INSTALL_PREBUILT
  else
    local avail_gib
    avail_gib=$(df -BG --output=avail "$tmp" | tail -n 1 | tr -dc '0-9')
    [ -n "$avail_gib" ] || avail_gib=0
    [ "$avail_gib" -ge 10 ] || refuse "free space on the build file system is under 10 GiB"
    mkdir -p "$tmp/src" "$tmp/target"
    git -C "$REPO_ROOT" archive "$commit" engine | tar -x -C "$tmp/src"
    [ -f "$tmp/src/engine/Cargo.toml" ] || refuse "engine_missing: $commit holds no engine/Cargo.toml"
    # The exported tree has no Git: the build script takes the tree id from ONT_TREE_ID.
    (cd "$tmp/src/engine" && flock "$CARGO_LOCK" env CARGO_TARGET_DIR="$tmp/target" CARGO_BUILD_JOBS=2 ONT_TREE_ID="$tree" cargo build --release -p ont --locked)
    built=$tmp/target/release/ont
  fi
  [ -x "$built" ] || refuse "built binary not found: $built"
  local got_commit
  got_commit=$(version_commit "$built" || true)
  [ "$got_commit" = "$tree" ] || refuse "built binary does not print the tree $tree of engine/ at $commit (got: ${got_commit:-none})"

  mkdir -p "$BIN_DIR"
  mkdir -p "$STORE_DIR" "$INSTALL_DIR"
  chmod 0700 "$STORE_DIR" "$INSTALL_DIR"

  local previous_sha=""
  if [ -f "$BIN_PATH" ]; then
    previous_sha=$(sha256_of "$BIN_PATH")
    cp "$BIN_PATH" "$INSTALL_DIR/ont.before-${previous_sha:0:12}"
    chmod 0600 "$INSTALL_DIR/ont.before-${previous_sha:0:12}"
    [ -f "$INSTALL_DIR/ont.before-${previous_sha:0:12}" ] &&
      [ "$(sha256_of "$INSTALL_DIR/ont.before-${previous_sha:0:12}")" = "$previous_sha" ] \
      || refuse "previous binary copy is missing or has the wrong sha256"
  fi

  local new_sha
  tmp_bin=$(mktemp "$BIN_DIR/.ont.XXXXXX")
  CLEANUP_BIN=$tmp_bin
  install -m 0755 "$built" "$tmp_bin"
  mv "$tmp_bin" "$BIN_PATH"
  new_sha=$(sha256_of "$BIN_PATH")
  if ! write_installed_json "$tree" "$new_sha" "$previous_sha"; then
    state_write_failed install "$previous_sha"
  fi
  prune_previous
  rm -rf "$tmp"

  printf 'installed_sha256: %s\n' "$new_sha"
  printf 'rollback command: %s rollback\n' "$SCRIPT_PATH"
  printf 'next: %s --store %s schema install --from %s --commit %s --path <path inside the repository>\n' "$BIN_PATH" "$STORE_DIR/ontology.sqlite" "$REPO_ROOT" "$commit"
  printf 'next: %s --store %s index\n' "$BIN_PATH" "$STORE_DIR/ontology.sqlite"
}

do_check() {
  if [ "$DRY_RUN" = "1" ]; then
    printf 'dry-run: check %s exists, its sha256 equals %s, its --version prints the recorded commit, and %s has mode 0700\n' "$BIN_PATH" "$INSTALLED_JSON" "$STORE_DIR"
    return 0
  fi
  [ -f "$BIN_PATH" ] || { printf 'mismatch: %s does not exist\n' "$BIN_PATH" >&2; exit 2; }
  printf 'exists: %s\n' "$BIN_PATH"
  [ -f "$INSTALLED_JSON" ] || { printf 'mismatch: %s does not exist\n' "$INSTALLED_JSON" >&2; exit 2; }
  local recorded_sha recorded_commit actual_sha got_commit mode
  recorded_sha=$(json_field "$INSTALLED_JSON" sha256)
  recorded_commit=$(json_field "$INSTALLED_JSON" commit)
  actual_sha=$(sha256_of "$BIN_PATH")
  [ "$actual_sha" = "$recorded_sha" ] || { printf 'mismatch: sha256 of %s is %s, installed.json records %s\n' "$BIN_PATH" "$actual_sha" "$recorded_sha" >&2; exit 2; }
  printf 'sha256: %s matches installed.json\n' "$actual_sha"
  got_commit=$(version_commit "$BIN_PATH" || true)
  [ "$got_commit" = "$recorded_commit" ] || { printf 'mismatch: --version commit is %s, installed.json records %s\n' "${got_commit:-none}" "$recorded_commit" >&2; exit 2; }
  printf 'version_commit: %s matches installed.json\n' "$got_commit"
  mode=$(stat -c '%a' "$STORE_DIR" 2>/dev/null || echo missing)
  [ "$mode" = "700" ] || { printf 'mismatch: %s mode is %s, want 0700\n' "$STORE_DIR" "$mode" >&2; exit 2; }
  printf 'store_dir_mode: 0700 (%s)\n' "$STORE_DIR"
}

do_rollback() {
  if [ "$DRY_RUN" = "1" ]; then
    printf 'dry-run: restore the previous binary named by %s over %s (temporary name then mv), verify its sha256, and rewrite %s; the store is not touched\n' "$INSTALLED_JSON" "$BIN_PATH" "$INSTALLED_JSON"
    return 0
  fi
  [ -f "$INSTALLED_JSON" ] || refuse "no installed.json; nothing to roll back"
  local previous_sha previous
  previous_sha=$(json_field "$INSTALLED_JSON" previous_sha256)
  [ -n "$previous_sha" ] || refuse "no previous binary recorded"
  previous=$INSTALL_DIR/ont.before-${previous_sha:0:12}
  [ -f "$previous" ] || refuse "previous binary not found: $previous"
  [ "$(sha256_of "$previous")" = "$previous_sha" ] || refuse "previous binary sha256 does not match installed.json"
  local restored_commit tmp_bin=""
  mkdir -p "$BIN_DIR"
  # The retained copy is 0600: execute a disposable copy before replacing ont.
  tmp_bin=$(mktemp "$BIN_DIR/.ont.XXXXXX")
  CLEANUP_BIN=$tmp_bin
  install -m 0755 "$previous" "$tmp_bin"
  restored_commit=$(version_commit "$tmp_bin" || true)
  [ -n "$restored_commit" ] || refuse "previous binary does not print a version line"
  mv "$tmp_bin" "$BIN_PATH"
  [ "$(sha256_of "$BIN_PATH")" = "$previous_sha" ] || refuse "restored binary sha256 mismatch"
  if ! write_installed_json "$restored_commit" "$previous_sha" ""; then
    state_write_failed rollback ""
  fi
  printf 'restored_sha256: %s\n' "$previous_sha"
  printf 'store untouched: %s and its schema were not changed\n' "$STORE_DIR"
}

prune_previous() {
  local count=0 path
  while IFS= read -r path; do
    count=$((count + 1))
    [ "$count" -le 3 ] || rm -f -- "$path"
  done < <(find "$INSTALL_DIR" -maxdepth 1 -type f -name 'ont.before-*' -printf '%T@ %p\n' | sort -rn | cut -d' ' -f2-)
}

case ${1:-} in
  install)
    if [ $# -eq 2 ]; then
      do_install "$2"
    elif [ $# -eq 5 ] && [ "$3" = --file ]; then
      do_install "$2" "$4" "$5"
    else
      refuse "usage: install <commit> [--file <path> <sha256>]"
    fi
    ;;
  check)
    [ $# -eq 1 ] || refuse "usage: check"
    do_check
    ;;
  rollback)
    [ $# -eq 1 ] || refuse "usage: rollback"
    do_rollback
    ;;
  *)
    printf 'usage: %s (install <commit> [--file <path> <sha256>]|check|rollback) [--dry-run]\n' "$SCRIPT_PATH" >&2
    exit 2
    ;;
esac
