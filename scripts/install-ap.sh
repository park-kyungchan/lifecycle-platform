#!/usr/bin/env bash
set -euo pipefail

INSTALL_DIR="${AP_INSTALL_DIR:-/usr/local/bin}"
BACKUP_DIR="${AP_BACKUP_DIR:-/var/lib/agent-platform/install}"
AP_BACKUP_KEEP=10
# Strip trailing slashes so a symlink cannot hide behind a directory suffix.
while [[ "$BACKUP_DIR" != / && "$BACKUP_DIR" == */ ]]; do
  BACKUP_DIR="${BACKUP_DIR%/}"
done
BUILD_BASE="${AP_INSTALL_BUILD_DIR:-/var/lib/agent-platform/build}"
# Strip trailing slashes: the check reads the base itself, never through a link.
while [[ "$BUILD_BASE" != / && "$BUILD_BASE" == */ ]]; do
  BUILD_BASE="${BUILD_BASE%/}"
done
INSTALLED="$INSTALL_DIR/ap"
LOCK_FILE="/var/lib/agent-platform/build.lock"
INSTALL_LOCK_FILE="${AP_INSTALL_LOCK:-/run/lock/ap-install.lock}"
SYSUSERS_BIN="${AP_SYSUSERS_BIN:-systemd-sysusers}"
SYSUSERS_ROOT="${AP_SYSUSERS_ROOT:-}"
while [[ -n "$SYSUSERS_ROOT" && "$SYSUSERS_ROOT" != / && "$SYSUSERS_ROOT" == */ ]]; do
  SYSUSERS_ROOT="${SYSUSERS_ROOT%/}"
done
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/.." && pwd)"
WORKTREE_DIR=""
BACKUP_TMP=""
STAGED_TMP=""
LOOKUP_RESULT=""

refuse() {
  local code="$1"
  local line="$2"
  printf '%s@install-ap.sh:%s%s\n' "$code" "$line" "${3:+: $3}" >&2
  exit 1
}

cleanup_worktree() {
  if [[ -n "$STAGED_TMP" ]]; then
    rm -f -- "$STAGED_TMP"
  fi
  if [[ -n "$BACKUP_TMP" ]]; then
    rm -f -- "$BACKUP_TMP"
  fi
  if [[ -n "$WORKTREE_DIR" && -d "$WORKTREE_DIR" ]]; then
    git -C "$REPO_ROOT" worktree remove --force "$WORKTREE_DIR" >/dev/null 2>&1 || rm -rf "$WORKTREE_DIR"
  fi
}

fsync_path() {
  local target="$1"
  python3 -I -B - "$target" <<'PY'
import os, sys
p = sys.argv[1]
flags = os.O_RDONLY | (getattr(os, "O_DIRECTORY", 0) if os.path.isdir(p) else 0)
fd = os.open(p, flags)
try:
    os.fsync(fd)
finally:
    os.close(fd)
PY
}

acquire_install_lock() {
  if ! { exec 9>"$INSTALL_LOCK_FILE"; } 2>/dev/null; then
    refuse "install_lock_unavailable" "$LINENO"
  fi
  if ! flock -n 9; then
    refuse "install_busy" "$LINENO"
  fi
}

check_install_dir_usable() {
  if [[ ! -d "$INSTALL_DIR" || ! -w "$INSTALL_DIR" ]]; then
    refuse "install_dir_unusable" "$LINENO"
  fi
}

check_backup_dir_usable() {
  local create="${1:-no}"
  if [[ -L "$BACKUP_DIR" || ( -e "$BACKUP_DIR" && ! -d "$BACKUP_DIR" ) ]]; then
    refuse "backup_dir_unusable" "$LINENO"
  fi
  if [[ ! -e "$BACKUP_DIR" && "$create" == yes ]]; then
    if ! mkdir -p -m 0755 -- "$BACKUP_DIR" || ! chmod 0755 -- "$BACKUP_DIR"; then
      refuse "backup_dir_unusable" "$LINENO"
    fi
  fi
  if [[ ! -d "$BACKUP_DIR" || -L "$BACKUP_DIR" || ! -w "$BACKUP_DIR" ]]; then
    refuse "backup_dir_unusable" "$LINENO"
  fi
}

# Prune old ap.before-<7-hex> rollback backups in BACKUP_DIR, keeping strictly
# the newest `keep` regular files (by mtime desc, then name desc) and reserving
# the slot of `keep_current` before counting so it is never deleted and total
# kept stays `keep`. Symlinks and non-matching names are never touched.
prune_ap_backups() {
  local keep_current="${1:-}"
  local keep="${2:-$AP_BACKUP_KEEP}"
  local keep_base=""
  if [[ -n "$keep_current" ]]; then
    keep_base="$(basename -- "$keep_current")"
  fi
  local -a entries=()
  local rec=""
  local base=""
  local path=""
  while IFS= read -r -d '' rec; do
    base="${rec#* }"
    [[ "$base" =~ ^ap\.before-[0-9a-f]{7}$ ]] || continue
    entries+=("$base")
  done < <(find "$BACKUP_DIR" -maxdepth 1 -type f -name 'ap.before-*' -printf '%T@ %f\0' 2>/dev/null | sort -z -t' ' -k1,1nr -k2,2r)

  local reserved=0
  for base in "${entries[@]}"; do
    if [[ -n "$keep_base" && "$base" == "$keep_base" ]]; then
      reserved=1
      break
    fi
  done

  local kept="$reserved"
  for base in "${entries[@]}"; do
    if [[ -n "$keep_base" && "$base" == "$keep_base" ]]; then
      continue
    fi
    if [[ "$kept" -lt "$keep" ]]; then
      kept=$((kept + 1))
      continue
    fi
    path="$BACKUP_DIR/$base"
    if [[ -f "$path" && ! -L "$path" ]]; then
      rm -f -- "$path" 2>/dev/null || true
    fi
  done
}

# True when the component, read as it stands (never through a link), is a
# directory owned by root or by the running uid that no group or other account
# can write; a sticky directory counts as writable.
build_component_safe() {
  local path="$1"
  if [[ -L "$path" ]]; then
    return 1
  fi
  local meta=""
  meta="$(stat -c '%u %a %F' -- "$path" 2>/dev/null)" || return 1
  local owner="${meta%% *}"
  local rest="${meta#* }"
  local mode="${rest%% *}"
  local kind="${rest#* }"
  if [[ "$kind" != directory ]]; then
    return 1
  fi
  if [[ "$owner" != 0 && "$owner" != "$EUID" ]]; then
    return 1
  fi
  if (( (8#$mode & 8#1022) != 0 )); then
    return 1
  fi
  return 0
}

# Walks the existing components of BUILD_BASE from / down; prints the deepest
# failing one (empty when none) and stops at an absent component, a link or a
# non-directory, so nothing is ever read through a link.
build_base_failing_component() {
  local failing=""
  if ! build_component_safe /; then
    failing=/
  fi
  local rest="${BUILD_BASE#/}"
  local current=""
  local comp=""
  while [[ -n "$rest" ]]; do
    comp="${rest%%/*}"
    if [[ "$rest" == */* ]]; then
      rest="${rest#*/}"
    else
      rest=""
    fi
    if [[ -z "$comp" ]]; then
      continue
    fi
    current="$current/$comp"
    if [[ ! -e "$current" && ! -L "$current" ]]; then
      break
    fi
    if ! build_component_safe "$current"; then
      failing="$current"
    fi
    if [[ -L "$current" || ! -d "$current" ]]; then
      break
    fi
  done
  printf '%s' "$failing"
}

check_build_base() {
  if [[ "$BUILD_BASE" != /* ]]; then
    refuse "build_dir_unsafe" "$LINENO" "$BUILD_BASE"
  fi
  # The base is cleared of every entry: the root directory never is one.
  if [[ "$BUILD_BASE" == / ]]; then
    refuse "build_dir_unsafe" "$LINENO" "/"
  fi
  local failing=""
  failing="$(build_base_failing_component)"
  if [[ -n "$failing" ]]; then
    refuse "build_dir_unsafe" "$LINENO" "$failing"
  fi
  if [[ ! -e "$BUILD_BASE" && ! -L "$BUILD_BASE" ]]; then
    if ! ( umask 077 && mkdir -p -- "$BUILD_BASE" ) 2>/dev/null; then
      refuse "build_dir_unusable" "$LINENO"
    fi
    failing="$(build_base_failing_component)"
    if [[ -n "$failing" ]]; then
      refuse "build_dir_unsafe" "$LINENO" "$failing"
    fi
  fi
  if [[ -L "$BUILD_BASE" || ! -d "$BUILD_BASE" ]]; then
    refuse "build_dir_unusable" "$LINENO"
  fi
}

# Removes every entry of the base, left by an install killed before its
# cleanup; runs under the install lock. A link is removed as a link.
clear_build_base() {
  if ! find "$BUILD_BASE" -mindepth 1 -maxdepth 1 -exec rm -rf --one-file-system -- {} + 2>/dev/null; then
    refuse "build_dir_unusable" "$LINENO"
  fi
  if [[ -n "$(find "$BUILD_BASE" -mindepth 1 -maxdepth 1 -print -quit 2>/dev/null)" ]]; then
    refuse "build_dir_unusable" "$LINENO"
  fi
}

parse_sysusers_entries() {
  local conf="$1"
  awk '
    {
      line = $0
      sub(/\r$/, "", line)
      sub(/^[[:space:]]+/, "", line)
      sub(/[[:space:]]+$/, "", line)
      if (line == "" || line ~ /^#/) next
      if (line ~ /^g[[:space:]]+/) {
        n = split(line, f, /[[:space:]]+/)
        if (n < 3 || n > 4) exit 1
        if (n == 4 && f[4] != "-") exit 1
        if (f[2] !~ /^[a-z_][a-z0-9_-]*$/ || f[3] !~ /^[0-9]+$/) exit 1
        printf "g\t%s\t%s\n", f[2], f[3]
        next
      }
      if (line ~ /^u[[:space:]]+/) {
        rest = line
        sub(/^u[[:space:]]+/, "", rest)
        if (!match(rest, /^[a-z_][a-z0-9_-]*[[:space:]]+/)) exit 1
        name = substr(rest, 1, RLENGTH)
        sub(/[[:space:]]+$/, "", name)
        rest = substr(rest, RLENGTH + 1)
        if (!match(rest, /^[0-9]+:[0-9]+[[:space:]]+/)) exit 1
        ids = substr(rest, 1, RLENGTH)
        sub(/[[:space:]]+$/, "", ids)
        split(ids, idp, ":")
        uid = idp[1]
        gid = idp[2]
        rest = substr(rest, RLENGTH + 1)
        if (match(rest, /^"[^"]*"[[:space:]]+/)) {
          rest = substr(rest, RLENGTH + 1)
        } else if (match(rest, /^[^[:space:]"]+[[:space:]]+/)) {
          rest = substr(rest, RLENGTH + 1)
        } else {
          exit 1
        }
        n = split(rest, tail, /[[:space:]]+/)
        if (n != 2) exit 1
        if (tail[1] !~ /^\// || tail[2] !~ /^\//) exit 1
        printf "u\t%s\t%s\t%s\t%s\t%s\n", name, uid, gid, tail[1], tail[2]
        next
      }
      exit 1
    }
  ' "$conf"
}

lookup_sysusers_db() {
  local db="$1"
  local key="$2"
  LOOKUP_RESULT=""
  if [[ -n "$SYSUSERS_ROOT" ]]; then
    local file="$SYSUSERS_ROOT/etc/$db"
    if [[ -L "$file" ]]; then
      refuse "sysusers_invalid_root" "$LINENO" "$file"
    fi
    if [[ ! -f "$file" ]]; then
      return 0
    fi
    if [[ "$key" =~ ^[0-9]+$ ]]; then
      if ! LOOKUP_RESULT="$(awk -F: -v k="$key" '$3 == k { print; exit }' "$file")"; then
        refuse "sysusers_verify_failed" "$LINENO" "$db"
      fi
    else
      if ! LOOKUP_RESULT="$(awk -F: -v k="$key" '$1 == k { print; exit }' "$file")"; then
        refuse "sysusers_verify_failed" "$LINENO" "$db"
      fi
    fi
  else
    local rc=0
    LOOKUP_RESULT="$(getent "$db" "$key" 2>/dev/null)" || rc=$?
    if [[ "$rc" -ne 0 && "$rc" -ne 2 ]]; then
      refuse "sysusers_verify_failed" "$LINENO" "$db"
    fi
  fi
}

check_sysusers_entries() {
  local phase="$1"
  local entries="$2"
  local kind="" a="" b="" c="" d="" e=""
  local by_name="" by_id=""
  local f1="" f2="" f3="" f4="" f5="" f6="" f7=""
  while IFS=$'\t' read -r kind a b c d e; do
    [[ -n "$kind" ]] || continue
    if [[ "$kind" == "g" ]]; then
      lookup_sysusers_db group "$a"
      by_name="$LOOKUP_RESULT"
      lookup_sysusers_db group "$b"
      by_id="$LOOKUP_RESULT"
      if [[ -n "$by_name" ]]; then
        IFS=: read -r f1 f2 f3 _ <<<"$by_name"
        if [[ "$f3" != "$b" ]]; then
          refuse "sysusers_conflict" "$LINENO" "group $a gid $f3 != $b"
        fi
      elif [[ "$phase" == "post" ]]; then
        refuse "sysusers_verify_failed" "$LINENO" "group $a missing"
      fi
      if [[ -n "$by_id" ]]; then
        IFS=: read -r f1 _ <<<"$by_id"
        if [[ "$f1" != "$a" ]]; then
          refuse "sysusers_conflict" "$LINENO" "gid $b owned by $f1 != $a"
        fi
      fi
    elif [[ "$kind" == "u" ]]; then
      lookup_sysusers_db passwd "$a"
      by_name="$LOOKUP_RESULT"
      lookup_sysusers_db passwd "$b"
      by_id="$LOOKUP_RESULT"
      if [[ -n "$by_name" ]]; then
        IFS=: read -r f1 f2 f3 f4 f5 f6 f7 <<<"$by_name"
        if [[ "$f3" != "$b" || "$f4" != "$c" || "$f6" != "$d" || "$f7" != "$e" ]]; then
          refuse "sysusers_conflict" "$LINENO" "user $a mismatch"
        fi
      elif [[ "$phase" == "post" ]]; then
        refuse "sysusers_verify_failed" "$LINENO" "user $a missing"
      fi
      if [[ -n "$by_id" ]]; then
        IFS=: read -r f1 _ <<<"$by_id"
        if [[ "$f1" != "$a" ]]; then
          refuse "sysusers_conflict" "$LINENO" "uid $b owned by $f1 != $a"
        fi
      fi
    fi
  done <<<"$entries"
}

apply_sysusers() {
  local conf="$1"
  if [[ ! -e "$conf" && ! -L "$conf" ]]; then
    return 0
  fi
  if [[ -L "$conf" || ! -f "$conf" ]]; then
    refuse "sysusers_invalid_config" "$LINENO"
  fi
  if [[ -n "$SYSUSERS_ROOT" ]]; then
    if [[ "$SYSUSERS_ROOT" != /* || "$SYSUSERS_ROOT" == / || -L "$SYSUSERS_ROOT" || ! -d "$SYSUSERS_ROOT" ]]; then
      refuse "sysusers_invalid_root" "$LINENO" "$SYSUSERS_ROOT"
    fi
  fi
  if ! command -v "$SYSUSERS_BIN" >/dev/null 2>&1; then
    refuse "sysusers_unavailable" "$LINENO"
  fi
  local entries=""
  if ! entries="$(parse_sysusers_entries "$conf")"; then
    refuse "sysusers_invalid_config" "$LINENO"
  fi
  check_sysusers_entries pre "$entries"
  local -a cmd=("$SYSUSERS_BIN")
  if [[ -n "$SYSUSERS_ROOT" ]]; then
    cmd+=("--root=$SYSUSERS_ROOT")
  fi
  cmd+=("$conf")
  if ! "${cmd[@]}"; then
    refuse "sysusers_failed" "$LINENO"
  fi
  check_sysusers_entries post "$entries"
}

# The accounts and the directories of a commit's deploy/, applied by every install, with or without a build.
apply_accounts() {
  local tree="$1"
  apply_sysusers "$tree/deploy/sysusers.d/agent-platform.conf"
  local tmpfiles_src="$tree/deploy/tmpfiles.d/agent-platform-runs.conf"
  if [[ -f "$tmpfiles_src" && ! -L "$tmpfiles_src" ]]; then
    local tmpfiles_dest="${SYSUSERS_ROOT}/etc/tmpfiles.d/agent-platform-runs.conf"
    install -d -m 0755 -- "$(dirname -- "$tmpfiles_dest")" || refuse "tmpfiles_install_failed" "$LINENO"
    install -m 0644 -- "$tmpfiles_src" "$tmpfiles_dest" || refuse "tmpfiles_install_failed" "$LINENO"
    if command -v systemd-tmpfiles >/dev/null 2>&1; then
      if [[ -n "$SYSUSERS_ROOT" ]]; then
        systemd-tmpfiles --root="$SYSUSERS_ROOT" --create /etc/tmpfiles.d/agent-platform-runs.conf || refuse "tmpfiles_failed" "$LINENO"
      else
        systemd-tmpfiles --create /etc/tmpfiles.d/agent-platform-runs.conf || refuse "tmpfiles_failed" "$LINENO"
      fi
    fi
  fi
}

# What a line of `ap --version` names: the commit of the build's tree, or its source key.
version_name() {
  local line="$1"
  printf '%s\n' "$line" | awk '{print $3}'
}

# The source key of a commit (specs/ap/deliver.md R87): the SHA-256 of the lines `git ls-tree` prints for the
# paths the commit's own crates/ap/source-inputs lists. Prints nothing for a commit without that list.
source_key() {
  local commit="$1"
  local listed=""
  listed="$(git -C "$REPO_ROOT" show "$commit:crates/ap/source-inputs" 2>/dev/null)" || return 0
  local -a inputs=()
  mapfile -t inputs <<<"$listed"
  git -C "$REPO_ROOT" ls-tree "$commit" -- "${inputs[@]}" | sha256sum | awk '{print $1}'
}

do_check() {
  local version_line="no_version_output"
  if [[ -x "$INSTALLED" ]]; then
    local out=""
    out="$("$INSTALLED" --version 2>/dev/null || true)"
    out="${out%%$'\n'*}"
    if [[ -n "$out" ]]; then
      version_line="$out"
    fi
  fi
  printf '%s\n' "$version_line"
  if [[ -f "$INSTALLED" ]]; then
    local sha=""
    sha="$(sha256sum "$INSTALLED" 2>/dev/null | awk '{print $1}' || true)"
    printf '%s\n' "$sha"
  else
    printf '%s\n' "missing"
  fi
  local origin_main=""
  origin_main="$(git -C "$REPO_ROOT" rev-parse origin/main 2>/dev/null || true)"
  if [[ -z "$origin_main" ]]; then
    origin_main="unknown"
  fi
  printf '%s\n' "$origin_main"
  local installed_name=""
  if [[ "$version_line" != "no_version_output" ]]; then
    installed_name="$(version_name "$version_line")"
  fi
  if [[ -n "$installed_name" && ( "$installed_name" == "$origin_main" || "$installed_name" == "$(source_key "$origin_main")" ) ]]; then
    printf '%s\n' "equal"
  else
    printf '%s\n' "differs"
  fi
  exit 0
}

# install <commit> [<source key>]. With the key of the commit the build is named by it, and an installed `ap` that
# already names it is not built again. Without a key the build names the commit: the form of a repair by hand, and
# of a delivery older than the key, which reads its pair by the commit.
do_install() {
  if [[ $# -ne 1 && $# -ne 2 ]]; then
    refuse "install_requires_expected_commit" "$LINENO"
  fi
  local expected="$1"
  local key="${2:-}"
  local name="${key:-$expected}"
  if [[ ! "$expected" =~ ^[0-9a-f]{40}$ ]]; then
    refuse "invalid_expected_commit" "$LINENO"
  fi
  if [[ -z "${CARGO_TARGET_DIR:-}" ]]; then
    refuse "missing_cargo_target_dir" "$LINENO"
  fi
  if [[ "$CARGO_TARGET_DIR" != /* ]]; then
    refuse "cargo_target_dir_not_absolute" "$LINENO"
  fi
  local target_norm=""
  target_norm="$(realpath -m "$CARGO_TARGET_DIR")"
  local repo_norm=""
  repo_norm="$(realpath -m "$REPO_ROOT")"
  if [[ "$target_norm" == "$repo_norm" || "$target_norm" == "$repo_norm"/* ]]; then
    refuse "cargo_target_dir_inside_repo" "$LINENO"
  fi
  check_install_dir_usable
  acquire_install_lock
  check_backup_dir_usable yes
  check_build_base
  clear_build_base
  git -C "$REPO_ROOT" worktree prune
  local origin_main=""
  origin_main="$(git -C "$REPO_ROOT" rev-parse origin/main 2>/dev/null || true)"
  if [[ -z "$origin_main" ]]; then
    refuse "origin_main_unavailable" "$LINENO"
  fi
  if [[ "$expected" != "$origin_main" ]]; then
    refuse "expected_not_origin_main" "$LINENO"
  fi
  if [[ $# -eq 2 && ( -z "$key" || "$key" != "$(source_key "$expected")" ) ]]; then
    refuse "source_key_differs" "$LINENO"
  fi
  trap cleanup_worktree EXIT
  if ! WORKTREE_DIR="$(mktemp -d -- "$BUILD_BASE/ap.XXXXXXXXXX")"; then
    WORKTREE_DIR=""
    refuse "build_dir_unusable" "$LINENO"
  fi
  if ! git -C "$REPO_ROOT" worktree add --detach "$WORKTREE_DIR" "$expected" >/dev/null; then
    refuse "worktree_add_failed" "$LINENO"
  fi
  local work_norm=""
  work_norm="$(realpath -m "$WORKTREE_DIR")"
  if [[ "$target_norm" == "$work_norm" || "$target_norm" == "$work_norm"/* ]]; then
    refuse "cargo_target_dir_inside_repo" "$LINENO"
  fi
  if [[ -n "$key" && "$(version_name "$("$INSTALLED" --version 2>/dev/null || true)")" == "$key" ]]; then
    apply_accounts "$WORKTREE_DIR"
    trap - EXIT
    cleanup_worktree
    WORKTREE_DIR=""
    return 0
  fi
  rm -f "$target_norm/release/ap"
  if ! (cd "$WORKTREE_DIR" && flock "$LOCK_FILE" env AP_SOURCE_KEY="$key" CARGO_TARGET_DIR="$target_norm" CARGO_BUILD_JOBS=2 cargo build --release -p ap --locked); then
    refuse "build_failed" "$LINENO"
  fi
  local built="$target_norm/release/ap"
  if [[ ! -x "$built" ]]; then
    refuse "built_binary_missing" "$LINENO"
  fi
  local backup=""
  local had_previous=0
  if [[ -f "$INSTALLED" ]]; then
    had_previous=1
    local current_sha=""
    current_sha="$(sha256sum "$INSTALLED" | awk '{print $1}')"
    if [[ -z "$current_sha" ]]; then
      refuse "installed_sha_unavailable" "$LINENO"
    fi
    backup="$BACKUP_DIR/ap.before-${current_sha:0:7}"
    if ! BACKUP_TMP="$(mktemp "$BACKUP_DIR/.ap.backup.XXXXXX")"; then
      refuse "backup_failed" "$LINENO"
    fi
    if ! cp "$INSTALLED" "$BACKUP_TMP"; then
      rm -f -- "$BACKUP_TMP"
      refuse "backup_failed" "$LINENO"
    fi
    if ! fsync_path "$BACKUP_TMP"; then
      rm -f -- "$BACKUP_TMP"
      refuse "backup_failed" "$LINENO"
    fi
    local backup_sha=""
    backup_sha="$(sha256sum "$BACKUP_TMP" 2>/dev/null | awk '{print $1}' || true)"
    if [[ "$backup_sha" != "$current_sha" ]]; then
      rm -f -- "$BACKUP_TMP"
      refuse "backup_failed" "$LINENO"
    fi
    if ! mv -T -- "$BACKUP_TMP" "$backup"; then
      rm -f -- "$BACKUP_TMP"
      refuse "backup_failed" "$LINENO"
    fi
    BACKUP_TMP=""
    if ! fsync_path "$BACKUP_DIR"; then
      refuse "backup_failed" "$LINENO"
    fi
  fi
  local tmp=""
  tmp="$(mktemp "$INSTALL_DIR/.ap.install.XXXXXX")"
  STAGED_TMP="$tmp"
  if ! install -m 0755 "$built" "$tmp"; then
    rm -f "$tmp"
    STAGED_TMP=""
    refuse "install_failed" "$LINENO"
  fi
  local staged_version=""
  staged_version="$("$tmp" --version 2>/dev/null || true)"
  staged_version="${staged_version%%$'\n'*}"
  if [[ "$(version_name "$staged_version")" != "$name" ]]; then
    rm -f "$tmp"
    STAGED_TMP=""
    refuse "staged_version_mismatch" "$LINENO"
  fi
  apply_accounts "$WORKTREE_DIR"
  if ! fsync_path "$tmp"; then
    rm -f "$tmp"
    STAGED_TMP=""
    refuse "install_failed" "$LINENO"
  fi
  if ! mv "$tmp" "$INSTALLED"; then
    rm -f "$tmp"
    STAGED_TMP=""
    refuse "install_move_failed" "$LINENO"
  fi
  STAGED_TMP=""
  if ! fsync_path "$INSTALL_DIR"; then
    refuse "install_move_failed" "$LINENO"
  fi
  local new_version=""
  new_version="$("$INSTALLED" --version 2>/dev/null || true)"
  new_version="${new_version%%$'\n'*}"
  if [[ "$(version_name "$new_version")" != "$name" ]]; then
    if [[ "$had_previous" -eq 1 && -n "$backup" && -f "$backup" ]]; then
      local restored=0
      local restore_tmp=""
      restore_tmp="$(mktemp "$INSTALL_DIR/.ap.restore.XXXXXX" || true)"
      if [[ -n "$restore_tmp" && -f "$restore_tmp" ]] && install -m 0755 "$backup" "$restore_tmp"; then
        if mv "$restore_tmp" "$INSTALLED"; then
          restored=1
        else
          rm -f "$restore_tmp"
        fi
      else
        [[ -n "$restore_tmp" ]] && rm -f "$restore_tmp"
      fi
      if [[ "$restored" -eq 1 ]]; then
        local restored_sha=""
        restored_sha="$(sha256sum "$INSTALLED" 2>/dev/null | awk '{print $1}' || true)"
        local backup_sha=""
        backup_sha="$(sha256sum "$backup" 2>/dev/null | awk '{print $1}' || true)"
        if [[ -n "$restored_sha" && "$restored_sha" == "$backup_sha" ]]; then
          printf '%s\n' "$backup" >&2
          refuse "installed_version_mismatch_restored" "$LINENO"
        fi
      fi
      printf '%s\n' "$backup" >&2
      printf '%s\n' "$INSTALLED" >&2
      refuse "restore_failed" "$LINENO"
    else
      rm -f "$INSTALLED"
    fi
    refuse "installed_version_mismatch_restored" "$LINENO"
  fi
  prune_ap_backups "$backup" "$AP_BACKUP_KEEP"
  trap - EXIT
  cleanup_worktree
  WORKTREE_DIR=""
}

do_rollback() {
  check_install_dir_usable
  if [[ $# -ne 1 ]]; then
    refuse "rollback_requires_before_file" "$LINENO"
  fi
  local before="$1"
  if [[ ! -f "$before" || -L "$before" ]]; then
    refuse "rollback_source_missing" "$LINENO"
  fi
  local base=""
  base="$(basename -- "$before")"
  if [[ ! "$base" =~ ^ap\.before-[0-9a-f]{7}$ ]]; then
    refuse "rollback_invalid_before_file" "$LINENO" "accepted directory: $(realpath -m -- "$BACKUP_DIR")"
  fi
  local before_dir=""
  before_dir="$(cd -- "$(dirname -- "$before")" && pwd -P)"
  local backup_dir_norm=""
  backup_dir_norm="$(realpath -m -- "$BACKUP_DIR")"
  if [[ "$before_dir" != "$backup_dir_norm" ]]; then
    refuse "rollback_invalid_before_file" "$LINENO" "accepted directory: $backup_dir_norm"
  fi
  check_backup_dir_usable
  local before_sha=""
  before_sha="$(sha256sum "$before" | awk '{print $1}')"
  if [[ "${base#ap.before-}" != "${before_sha:0:7}" ]]; then
    refuse "rollback_backup_hash_mismatch" "$LINENO"
  fi
  acquire_install_lock
  local tmp=""
  tmp="$(mktemp "$INSTALL_DIR/.ap.rollback.XXXXXX")"
  if ! install -m 0755 "$before" "$tmp"; then
    rm -f "$tmp"
    refuse "rollback_install_failed" "$LINENO"
  fi
  if ! fsync_path "$tmp"; then
    rm -f "$tmp"
    refuse "rollback_install_failed" "$LINENO"
  fi
  if ! mv "$tmp" "$INSTALLED"; then
    rm -f "$tmp"
    refuse "rollback_move_failed" "$LINENO"
  fi
  if ! fsync_path "$INSTALL_DIR"; then
    refuse "rollback_move_failed" "$LINENO"
  fi
  local out=""
  out="$("$INSTALLED" --version 2>/dev/null || true)"
  out="${out%%$'\n'*}"
  if [[ -n "$out" ]]; then
    printf '%s\n' "$out"
  else
    printf '%s\n' "no_version_output"
  fi
}

do_backup() {
  if [[ $# -ne 0 ]]; then
    refuse "backup_takes_no_arguments" "$LINENO"
  fi
  check_install_dir_usable
  acquire_install_lock
  check_backup_dir_usable yes
  if [[ ! -f "$INSTALLED" || -L "$INSTALLED" ]]; then
    refuse "installed_binary_missing" "$LINENO"
  fi
  local current_sha=""
  current_sha="$(sha256sum "$INSTALLED" | awk '{print $1}')"
  if [[ -z "$current_sha" || ! "$current_sha" =~ ^[0-9a-f]{64}$ ]]; then
    refuse "installed_sha_unavailable" "$LINENO"
  fi
  local backup="$BACKUP_DIR/ap.before-${current_sha:0:7}"
  trap cleanup_worktree EXIT
  if ! BACKUP_TMP="$(mktemp "$BACKUP_DIR/.ap.backup.XXXXXX")"; then
    BACKUP_TMP=""
    refuse "backup_failed" "$LINENO"
  fi
  if ! cp "$INSTALLED" "$BACKUP_TMP"; then
    rm -f -- "$BACKUP_TMP"
    BACKUP_TMP=""
    refuse "backup_failed" "$LINENO"
  fi
  if ! fsync_path "$BACKUP_TMP"; then
    rm -f -- "$BACKUP_TMP"
    BACKUP_TMP=""
    refuse "backup_failed" "$LINENO"
  fi
  local backup_sha=""
  backup_sha="$(sha256sum "$BACKUP_TMP" 2>/dev/null | awk '{print $1}' || true)"
  if [[ "$backup_sha" != "$current_sha" ]]; then
    rm -f -- "$BACKUP_TMP"
    BACKUP_TMP=""
    refuse "backup_failed" "$LINENO"
  fi
  if ! mv -T -- "$BACKUP_TMP" "$backup"; then
    rm -f -- "$BACKUP_TMP"
    BACKUP_TMP=""
    refuse "backup_failed" "$LINENO"
  fi
  BACKUP_TMP=""
  if ! fsync_path "$BACKUP_DIR"; then
    refuse "backup_failed" "$LINENO"
  fi
  local final_sha=""
  final_sha="$(sha256sum "$backup" 2>/dev/null | awk '{print $1}' || true)"
  if [[ "$final_sha" != "$current_sha" ]]; then
    refuse "backup_failed" "$LINENO"
  fi
  trap - EXIT
  printf 'backup=%s\nsha256=%s\n' "$backup" "$final_sha"
}

main() {
  if [[ $# -lt 1 ]]; then
    refuse "unknown_mode" "$LINENO"
  fi
  local mode="$1"
  case "$mode" in
    check)
      if [[ $# -ne 1 ]]; then
        refuse "check_takes_no_arguments" "$LINENO"
      fi
      do_check
      ;;
    backup|--backup-only)
      shift
      do_backup "$@"
      ;;
    install)
      shift
      do_install "$@"
      ;;
    rollback)
      shift
      do_rollback "$@"
      ;;
    *)
      refuse "unknown_mode" "$LINENO"
      ;;
  esac
}

main "$@"
