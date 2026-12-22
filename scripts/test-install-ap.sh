#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_SCRIPT="$SCRIPT_DIR/install-ap.sh"
TMP_ROOT="$(mktemp -d)"
HOME_ROOT=""
trap 'rm -rf "$TMP_ROOT"; [[ -z "$HOME_ROOT" ]] || rm -rf "$HOME_ROOT"' EXIT
FAILURES=0
LOCK_FILE="$TMP_ROOT/ap-install.lock"
BACKUP_DIR="$TMP_ROOT/backups"
export AP_BACKUP_DIR="$BACKUP_DIR"
mkdir -m 0755 "$BACKUP_DIR"

report() {
  local status="$1"
  local name="$2"
  printf '%s %s\n' "$status" "$name"
  if [[ "$status" == "FAIL" ]]; then
    FAILURES=$((FAILURES + 1))
  fi
}

make_fake_ap() {
  local path="$1"
  local rev="$2"
  cat >"$path" <<EOF
#!/usr/bin/env bash
printf 'ap 0.1.0 %s\n' '$rev'
EOF
  chmod +x "$path"
}

# Runs a command expected to refuse; $1=case $2=expected code, rest=command.
expect_refusal() {
  local name="$1"
  local expected="$2"
  shift 2
  local out="$TMP_ROOT/$name.out"
  local err="$TMP_ROOT/$name.err"
  if "$@" >"$out" 2>"$err"; then
    report FAIL "$name"
  elif grep -q "^${expected}@" "$err"; then
    report ok "$name"
  else
    report FAIL "$name"
  fi
}

INSTALL_DIR1="$TMP_ROOT/install1"
mkdir -p "$INSTALL_DIR1"

expect_refusal malformed_commit invalid_expected_commit \
  env AP_INSTALL_DIR="$INSTALL_DIR1" AP_INSTALL_LOCK="$LOCK_FILE" CARGO_TARGET_DIR="$TMP_ROOT/target" bash "$INSTALL_SCRIPT" install not-a-commit

expect_refusal relative_cargo_target_dir cargo_target_dir_not_absolute \
  env AP_INSTALL_DIR="$INSTALL_DIR1" AP_INSTALL_LOCK="$LOCK_FILE" CARGO_TARGET_DIR="relative/target" bash "$INSTALL_SCRIPT" install 0000000000000000000000000000000000000000

INSTALL_DIR2="$TMP_ROOT/install2"
mkdir -p "$INSTALL_DIR2"
make_fake_ap "$INSTALL_DIR2/ap" 1111111111111111111111111111111111111111
printf 'wrong\n' >"$INSTALL_DIR2/not-a-backup"
expect_refusal rollback_wrong_name rollback_invalid_before_file \
  env AP_INSTALL_DIR="$INSTALL_DIR2" AP_INSTALL_LOCK="$LOCK_FILE" bash "$INSTALL_SCRIPT" rollback "$INSTALL_DIR2/not-a-backup"

# A staged backup is never an accepted rollback source.
printf 'staged backup\n' >"$BACKUP_DIR/.ap.backup.abcdef"
expect_refusal rollback_temporary_backup rollback_invalid_before_file \
  env AP_INSTALL_DIR="$INSTALL_DIR2" AP_INSTALL_LOCK="$LOCK_FILE" bash "$INSTALL_SCRIPT" rollback "$BACKUP_DIR/.ap.backup.abcdef"

# install_busy: another process holds the lock
HOLDER_READY="$TMP_ROOT/holder.ready"
( exec 8>"$LOCK_FILE"; flock 8; printf 'ready\n' >"$HOLDER_READY"; sleep 5 ) &
HOLDER_PID=$!
for _ in 1 2 3 4 5 6 7 8 9 10; do
  [[ -f "$HOLDER_READY" ]] && break
  sleep 0.1
done
expect_refusal install_busy install_busy \
  env AP_INSTALL_DIR="$INSTALL_DIR1" AP_INSTALL_LOCK="$LOCK_FILE" CARGO_TARGET_DIR="$TMP_ROOT/target" bash "$INSTALL_SCRIPT" install 0000000000000000000000000000000000000000
kill "$HOLDER_PID" 2>/dev/null || true
wait "$HOLDER_PID" 2>/dev/null || true

# install_dir_unusable: AP_INSTALL_DIR does not exist
expect_refusal install_dir_unusable install_dir_unusable \
  env AP_INSTALL_DIR="$TMP_ROOT/no-such-dir" AP_INSTALL_LOCK="$LOCK_FILE" CARGO_TARGET_DIR="$TMP_ROOT/target" bash "$INSTALL_SCRIPT" install 0000000000000000000000000000000000000000

# rollback_backup_hash_mismatch: name prefix differs from file sha256
INSTALL_DIR_HASH="$TMP_ROOT/install-hash"
mkdir -p "$INSTALL_DIR_HASH"
make_fake_ap "$INSTALL_DIR_HASH/ap" 1111111111111111111111111111111111111111
make_fake_ap "$TMP_ROOT/hash-source" aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
HASH_SHA="$(sha256sum "$TMP_ROOT/hash-source" | awk '{print $1}')"
WRONG_PREFIX="0000000"
if [[ "${HASH_SHA:0:7}" == "$WRONG_PREFIX" ]]; then
  WRONG_PREFIX="1111111"
fi
cp "$TMP_ROOT/hash-source" "$BACKUP_DIR/ap.before-$WRONG_PREFIX"
expect_refusal rollback_backup_hash_mismatch rollback_backup_hash_mismatch \
  env AP_INSTALL_DIR="$INSTALL_DIR_HASH" AP_INSTALL_LOCK="$LOCK_FILE" bash "$INSTALL_SCRIPT" rollback "$BACKUP_DIR/ap.before-$WRONG_PREFIX"

# rollback round trip: backup name must be the file's own sha256 prefix
INSTALL_DIR3="$TMP_ROOT/install3"
mkdir -p "$INSTALL_DIR3"
make_fake_ap "$TMP_ROOT/roundtrip-source" aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
BEFORE_SHA="$(sha256sum "$TMP_ROOT/roundtrip-source" | awk '{print $1}')"
BACKUP_NAME="ap.before-${BEFORE_SHA:0:7}"
cp "$TMP_ROOT/roundtrip-source" "$BACKUP_DIR/$BACKUP_NAME"
cp "$TMP_ROOT/roundtrip-source" "$INSTALL_DIR3/$BACKUP_NAME"
expect_refusal rollback_install_dir rollback_invalid_before_file \
  env AP_INSTALL_DIR="$INSTALL_DIR3" AP_INSTALL_LOCK="$LOCK_FILE" bash "$INSTALL_SCRIPT" rollback "$INSTALL_DIR3/$BACKUP_NAME"
if grep -Fq "accepted directory: $BACKUP_DIR" "$TMP_ROOT/rollback_install_dir.err"; then
  report ok rollback_accepted_directory_message
else
  report FAIL rollback_accepted_directory_message
fi

make_fake_ap "$INSTALL_DIR3/ap" bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
if env AP_INSTALL_DIR="$INSTALL_DIR3" AP_INSTALL_LOCK="$LOCK_FILE" bash "$INSTALL_SCRIPT" rollback "$BACKUP_DIR/$BACKUP_NAME" >"$TMP_ROOT/rollback_round_trip.out" 2>"$TMP_ROOT/rollback_round_trip.err"; then
  AFTER_SHA="$(sha256sum "$INSTALL_DIR3/ap" | awk '{print $1}')"
  if [[ "$BEFORE_SHA" == "$AFTER_SHA" ]]; then
    report ok rollback_round_trip
  else
    report FAIL rollback_round_trip
  fi
else
  report FAIL rollback_round_trip
fi

# check exits 0 and writes nothing
INSTALL_DIR4="$TMP_ROOT/install4"
mkdir -p "$INSTALL_DIR4"
make_fake_ap "$INSTALL_DIR4/ap" cccccccccccccccccccccccccccccccccccccccc
SNAP_BEFORE="$(find "$INSTALL_DIR4" "$BACKUP_DIR" -type f -exec sha256sum {} + | sort)"
if env AP_INSTALL_DIR="$INSTALL_DIR4" AP_INSTALL_LOCK="$LOCK_FILE" bash "$INSTALL_SCRIPT" check >"$TMP_ROOT/check_writes_nothing.out" 2>"$TMP_ROOT/check_writes_nothing.err"; then
  SNAP_AFTER="$(find "$INSTALL_DIR4" "$BACKUP_DIR" -type f -exec sha256sum {} + | sort)"
  if [[ "$SNAP_BEFORE" == "$SNAP_AFTER" ]]; then
    report ok check_writes_nothing
  else
    report FAIL check_writes_nothing
  fi
else
  report FAIL check_writes_nothing
fi

# check must not create an absent backup directory.
MISSING_BACKUP="$TMP_ROOT/missing-backups"
if env AP_BACKUP_DIR="$MISSING_BACKUP" AP_INSTALL_DIR="$INSTALL_DIR4" AP_INSTALL_LOCK="$LOCK_FILE" bash "$INSTALL_SCRIPT" check >"$TMP_ROOT/check_missing.out" 2>"$TMP_ROOT/check_missing.err" && [[ ! -e "$MISSING_BACKUP" ]]; then
  report ok check_missing_backup_directory
else
  report FAIL check_missing_backup_directory
fi

# Invalid backup directories refuse before any build or replacement.
EXPECTED_SHA="$(sha256sum "$INSTALL_DIR4/ap" | awk '{print $1}')"
ln -s "$BACKUP_DIR" "$TMP_ROOT/backup-link"
printf 'not a directory\n' >"$TMP_ROOT/backup-file"
for bad_backup in "$TMP_ROOT/backup-link" "$TMP_ROOT/backup-link/" "$TMP_ROOT/backup-file"; do
  expect_refusal "backup_dir_unusable_$(basename "$bad_backup")" backup_dir_unusable \
    env AP_BACKUP_DIR="$bad_backup" AP_INSTALL_DIR="$INSTALL_DIR4" AP_INSTALL_LOCK="$LOCK_FILE" CARGO_TARGET_DIR="$TMP_ROOT/target" bash "$INSTALL_SCRIPT" install 0000000000000000000000000000000000000000
done
AFTER_SHA="$(sha256sum "$INSTALL_DIR4/ap" | awk '{print $1}')"
if [[ "$AFTER_SHA" == "$EXPECTED_SHA" ]]; then
  report ok backup_refusal_preserves_installed
else
  report FAIL backup_refusal_preserves_installed
fi

# The build base: every refusal names the deepest failing component; each case
# stops before any build (the expected commit 40 zeros is never origin/main).
ZEROS=0000000000000000000000000000000000000000

# Runs a refusing install with the build base $2; $3 is the expected code and
# $4 the component the refusal names.
expect_build_refusal() {
  local name="$1"
  local base="$2"
  local code="$3"
  local component="$4"
  expect_refusal "$name" "$code" \
    env AP_INSTALL_BUILD_DIR="$base" AP_INSTALL_DIR="$INSTALL_DIR1" AP_INSTALL_LOCK="$LOCK_FILE" CARGO_TARGET_DIR="$TMP_ROOT/target" bash "$INSTALL_SCRIPT" install "$ZEROS"
  local line=""
  line="$(grep -m 1 "^${code}@" "$TMP_ROOT/$name.err" || true)"
  if [[ "$line" =~ ^${code}@install-ap\.sh:[0-9]+:\ (.*)$ && "${BASH_REMATCH[1]}" == "$component" ]]; then
    report ok "${name}_component"
  else
    report FAIL "${name}_component"
  fi
}

mkdir -m 0777 "$TMP_ROOT/open"
expect_build_refusal build_dir_group_other_writable "$TMP_ROOT/open/build" build_dir_unsafe "$TMP_ROOT/open"
if [[ ! -e "$TMP_ROOT/open/build" ]]; then
  report ok build_dir_unsafe_creates_nothing
else
  report FAIL build_dir_unsafe_creates_nothing
fi

mkdir -m 1777 "$TMP_ROOT/sticky"
expect_build_refusal build_dir_sticky "$TMP_ROOT/sticky/build" build_dir_unsafe "$TMP_ROOT/sticky"

mkdir -m 0700 "$TMP_ROOT/real"
ln -s "$TMP_ROOT/real" "$TMP_ROOT/link"
expect_build_refusal build_dir_link "$TMP_ROOT/link/build" build_dir_unsafe "$TMP_ROOT/link"
expect_build_refusal build_dir_link_slash "$TMP_ROOT/link/" build_dir_unsafe "$TMP_ROOT/link"
if [[ ! -e "$TMP_ROOT/real/build" ]]; then
  report ok build_dir_link_creates_nothing
else
  report FAIL build_dir_link_creates_nothing
fi

expect_build_refusal build_dir_relative "relative/build" build_dir_unsafe "relative/build"

if ! command -v systemd-sysusers >/dev/null 2>&1; then
  printf 'skip sysusers_config_validation: systemd-sysusers not installed\n'
else
  SYSUSERS_CONF="$SCRIPT_DIR/../deploy/sysusers.d/agent-platform.conf"
  SYSROOT_CFG="$TMP_ROOT/sysroot-cfg"
  mkdir -p "$SYSROOT_CFG/etc"
  if systemd-sysusers --root="$SYSROOT_CFG" --dry-run "$SYSUSERS_CONF" >"$TMP_ROOT/sysusers_dry.out" 2>"$TMP_ROOT/sysusers_dry.err"; then
    report ok sysusers_config_dry_run
  else
    report FAIL sysusers_config_dry_run
  fi
  if [[ ! -e "$SYSROOT_CFG/etc/passwd" ]]; then
    report ok sysusers_config_dry_run_writes_nothing
  else
    report FAIL sysusers_config_dry_run_writes_nothing
  fi
  if systemd-sysusers --root="$SYSROOT_CFG" "$SYSUSERS_CONF" >"$TMP_ROOT/sysusers_apply1.out" 2>"$TMP_ROOT/sysusers_apply1.err"; then
    EXPECTED_PASSWD=$'ap-rule:x:970:970:agent-platform rule engine:/nonexistent:/usr/sbin/nologin\nap-stage:x:971:971:agent-platform stage runner:/nonexistent:/usr/sbin/nologin\nkcpalantir-feed:x:972:972:kcpalantir.tech read-only PG17 feed publisher:/nonexistent:/usr/sbin/nologin'
    EXPECTED_GROUP=$'ap-rule:x:970:\nap-stage:x:971:\nkcpalantir-feed:x:972:'
    ACTUAL_PASSWD="$(cat "$SYSROOT_CFG/etc/passwd" 2>/dev/null || true)"
    ACTUAL_GROUP="$(cat "$SYSROOT_CFG/etc/group" 2>/dev/null || true)"
    if [[ "$ACTUAL_PASSWD" == "$EXPECTED_PASSWD" && "$ACTUAL_GROUP" == "$EXPECTED_GROUP" ]]; then
      report ok sysusers_config_entries
    else
      report FAIL sysusers_config_entries
    fi
    if [[ -f "$SYSROOT_CFG/etc/shadow" && ! -L "$SYSROOT_CFG/etc/shadow" ]]; then
      SHADOW_MODE="$(stat -c '%a' "$SYSROOT_CFG/etc/shadow" 2>/dev/null || echo '')"
      chmod u+r "$SYSROOT_CFG/etc/shadow" 2>/dev/null || true
      if awk -F: '
        $1 == "ap-rule" || $1 == "ap-stage" || $1 == "kcpalantir-feed" {
          seen[$1] = 1
          if ($2 !~ /^[!*]+$/) bad = 1
        }
        END { exit (bad || !seen["ap-rule"] || !seen["ap-stage"] || !seen["kcpalantir-feed"]) ? 1 : 0 }
      ' "$SYSROOT_CFG/etc/shadow"; then
        report ok sysusers_config_passwords_locked
      else
        report FAIL sysusers_config_passwords_locked
      fi
      [[ -n "$SHADOW_MODE" ]] && chmod "$SHADOW_MODE" "$SYSROOT_CFG/etc/shadow" 2>/dev/null || true
    else
      report FAIL sysusers_config_passwords_locked
    fi
    SNAP_SYS1="$(sha256sum "$SYSROOT_CFG/etc/passwd" "$SYSROOT_CFG/etc/group")"
    if systemd-sysusers --root="$SYSROOT_CFG" "$SYSUSERS_CONF" >"$TMP_ROOT/sysusers_apply2.out" 2>"$TMP_ROOT/sysusers_apply2.err"; then
      SNAP_SYS2="$(sha256sum "$SYSROOT_CFG/etc/passwd" "$SYSROOT_CFG/etc/group")"
      if [[ "$SNAP_SYS1" == "$SNAP_SYS2" ]]; then
        report ok sysusers_config_idempotent
      else
        report FAIL sysusers_config_idempotent
      fi
    else
      report FAIL sysusers_config_idempotent
    fi
  else
    report FAIL sysusers_config_entries
  fi
fi

# True when every existing component of $1 passes the installer's check.
path_passes_check() {
  local path="$1"
  local current=""
  local comp=""
  local meta=""
  local owner=""
  local mode=""
  local kind=""
  local -a parts=()
  IFS=/ read -r -a parts <<<"$path"
  for comp in / "${parts[@]}"; do
    [[ -n "$comp" ]] || continue
    if [[ "$comp" == / ]]; then
      current=/
    else
      current="${current%/}/$comp"
    fi
    [[ ! -L "$current" ]] || return 1
    meta="$(stat -c '%u %a %F' -- "$current" 2>/dev/null)" || return 1
    read -r owner mode kind <<<"$meta"
    [[ "$kind" == directory ]] || return 1
    [[ "$owner" == 0 || "$owner" == "$EUID" ]] || return 1
    (( (8#$mode & 8#1022) == 0 )) || return 1
  done
}

# The cases that create and clear a base run a copy of the installer in a
# scratch repository, so its `git worktree prune` touches no real repository.
# Their base lies in a temporary home of the test's own, made under the first
# of HOME, TMPDIR and /tmp where a directory can be made and its path passes
# the installer's check: a stage's view holds HOME read-only, and a runner's
# /tmp is sticky.
for base in "${HOME:-}" "${TMPDIR:-}" /tmp; do
  [[ -n "$base" ]] || continue
  made="$(mktemp -d -p "$base" 2>/dev/null)" || continue
  if path_passes_check "$made"; then
    HOME_ROOT="$made"
    break
  fi
  rm -rf -- "$made"
done
if [[ -z "$HOME_ROOT" ]]; then
  printf 'skip build_dir_created build_dir_leftover_removed: no directory under HOME, TMPDIR or /tmp passes the build base check\n'
  [ -z "${CHECK_SKIPS:-}" ] || echo install-ap-build-dir >> "$CHECK_SKIPS"
else
  SCRATCH_REPO="$HOME_ROOT/repo"
  mkdir -p "$SCRATCH_REPO/scripts"
  cp "$INSTALL_SCRIPT" "$SCRATCH_REPO/scripts/install-ap.sh"
  git -C "$SCRATCH_REPO" init -q
  git -C "$SCRATCH_REPO" -c user.name=test -c user.email=test@example.invalid -c commit.gpgsign=false commit -q --allow-empty --no-verify -m scratch
  git -C "$SCRATCH_REPO" update-ref refs/remotes/origin/main HEAD
  SCRATCH_INSTALL="$SCRATCH_REPO/scripts/install-ap.sh"
  NEW_BASE="$HOME_ROOT/parent/build"

  expect_refusal build_dir_created expected_not_origin_main \
    env AP_INSTALL_BUILD_DIR="$NEW_BASE/" AP_INSTALL_DIR="$INSTALL_DIR1" AP_INSTALL_LOCK="$LOCK_FILE" CARGO_TARGET_DIR="$TMP_ROOT/target" bash "$SCRATCH_INSTALL" install "$ZEROS"
  if [[ "$(stat -c '%a' -- "$HOME_ROOT/parent" "$NEW_BASE" 2>/dev/null | tr '\n' ' ')" == "700 700 " ]]; then
    report ok build_dir_created_mode
  else
    report FAIL build_dir_created_mode
  fi

  mkdir -m 0700 "$HOME_ROOT/outside"
  printf 'kept\n' >"$HOME_ROOT/outside/file"
  mkdir -p "$NEW_BASE/ap.left/deep"
  printf 'left\n' >"$NEW_BASE/ap.left/deep/file"
  printf 'left\n' >"$NEW_BASE/.hidden"
  ln -s "$HOME_ROOT/outside" "$NEW_BASE/link"
  expect_refusal build_dir_leftover_removed expected_not_origin_main \
    env AP_INSTALL_BUILD_DIR="$NEW_BASE" AP_INSTALL_DIR="$INSTALL_DIR1" AP_INSTALL_LOCK="$LOCK_FILE" CARGO_TARGET_DIR="$TMP_ROOT/target" bash "$SCRATCH_INSTALL" install "$ZEROS"
  if [[ -d "$NEW_BASE" && -z "$(find "$NEW_BASE" -mindepth 1 -print -quit)" && -f "$HOME_ROOT/outside/file" ]]; then
    report ok build_dir_leftover_removed_contents
  else
    report FAIL build_dir_leftover_removed_contents
  fi

  # End-to-end sysusers wiring in do_install with a scratch repo and fake cargo.
  FAKE_BIN="$TMP_ROOT/fake-bin"
  mkdir -p "$FAKE_BIN"
  cat >"$FAKE_BIN/cargo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
mkdir -p "$CARGO_TARGET_DIR/release"
cat >"$CARGO_TARGET_DIR/release/ap" <<INNER
#!/usr/bin/env bash
printf 'ap 0.1.0 %s\n' '$FAKE_AP_COMMIT'
INNER
chmod +x "$CARGO_TARGET_DIR/release/ap"
EOF
  chmod +x "$FAKE_BIN/cargo"
  cat >"$FAKE_BIN/fail-sysusers" <<'EOF'
#!/usr/bin/env bash
exit 1
EOF
  chmod +x "$FAKE_BIN/fail-sysusers"
  cat >"$FAKE_BIN/noop-sysusers" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
  chmod +x "$FAKE_BIN/noop-sysusers"

  SYS_SCRATCH_REPO="$HOME_ROOT/sysusers-repo"
  mkdir -p "$SYS_SCRATCH_REPO/scripts" "$SYS_SCRATCH_REPO/deploy/sysusers.d"
  sed "s|^LOCK_FILE=\".*\"$|LOCK_FILE=\"$TMP_ROOT/sysusers-build.lock\"|" "$INSTALL_SCRIPT" >"$SYS_SCRATCH_REPO/scripts/install-ap.sh"
  cp "$SCRIPT_DIR/../deploy/sysusers.d/agent-platform.conf" "$SYS_SCRATCH_REPO/deploy/sysusers.d/agent-platform.conf"
  git -C "$SYS_SCRATCH_REPO" init -q
  git -C "$SYS_SCRATCH_REPO" add scripts/install-ap.sh deploy/sysusers.d/agent-platform.conf
  git -C "$SYS_SCRATCH_REPO" -c user.name=test -c user.email=test@example.invalid -c commit.gpgsign=false commit -q --no-verify -m sysusers
  git -C "$SYS_SCRATCH_REPO" update-ref refs/remotes/origin/main HEAD
  SYS_COMMIT="$(git -C "$SYS_SCRATCH_REPO" rev-parse HEAD)"
  SYS_INSTALL="$SYS_SCRATCH_REPO/scripts/install-ap.sh"
  SYS_INSTALL_DIR="$TMP_ROOT/sys-install-dir"
  SYS_BACKUP_DIR="$TMP_ROOT/sys-backups"
  SYS_TARGET_DIR="$TMP_ROOT/sys-target"
  SYS_BUILD_DIR="$HOME_ROOT/sys-build"
  mkdir -p "$SYS_INSTALL_DIR" "$SYS_BACKUP_DIR" "$SYS_TARGET_DIR"
  PREV_COMMIT="1111111111111111111111111111111111111111"
  make_fake_ap "$SYS_INSTALL_DIR/ap" "$PREV_COMMIT"
  PREV_SHA="$(sha256sum "$SYS_INSTALL_DIR/ap" | awk '{print $1}')"

  if command -v systemd-sysusers >/dev/null 2>&1; then
    SYSROOT_E2E="$TMP_ROOT/sysroot-e2e"
    mkdir -p "$SYSROOT_E2E/etc"
    if env PATH="$FAKE_BIN:$PATH" FAKE_AP_COMMIT="$SYS_COMMIT" \
      AP_INSTALL_DIR="$SYS_INSTALL_DIR" AP_BACKUP_DIR="$SYS_BACKUP_DIR" \
      AP_INSTALL_BUILD_DIR="$SYS_BUILD_DIR" AP_INSTALL_LOCK="$LOCK_FILE" \
      AP_SYSUSERS_ROOT="$SYSROOT_E2E" CARGO_TARGET_DIR="$SYS_TARGET_DIR" \
      bash "$SYS_INSTALL" install "$SYS_COMMIT" >"$TMP_ROOT/sys_e2e1.out" 2>"$TMP_ROOT/sys_e2e1.err"; then
      if [[ "$("$SYS_INSTALL_DIR/ap" --version)" == "ap 0.1.0 $SYS_COMMIT" ]] \
        && grep -qx 'ap-rule:x:970:970:agent-platform rule engine:/nonexistent:/usr/sbin/nologin' "$SYSROOT_E2E/etc/passwd" \
        && grep -qx 'ap-stage:x:971:971:agent-platform stage runner:/nonexistent:/usr/sbin/nologin' "$SYSROOT_E2E/etc/passwd" \
        && grep -qx 'kcpalantir-feed:x:972:972:kcpalantir.tech read-only PG17 feed publisher:/nonexistent:/usr/sbin/nologin' "$SYSROOT_E2E/etc/passwd" \
        && grep -qx 'ap-rule:x:970:' "$SYSROOT_E2E/etc/group" \
        && grep -qx 'ap-stage:x:971:' "$SYSROOT_E2E/etc/group" \
        && grep -qx 'kcpalantir-feed:x:972:' "$SYSROOT_E2E/etc/group"; then
        report ok sysusers_install_ok
      else
        report FAIL sysusers_install_ok
      fi
      E2E_SNAP1="$(sha256sum "$SYSROOT_E2E/etc/passwd" "$SYSROOT_E2E/etc/group")"
      if env PATH="$FAKE_BIN:$PATH" FAKE_AP_COMMIT="$SYS_COMMIT" \
        AP_INSTALL_DIR="$SYS_INSTALL_DIR" AP_BACKUP_DIR="$SYS_BACKUP_DIR" \
        AP_INSTALL_BUILD_DIR="$SYS_BUILD_DIR" AP_INSTALL_LOCK="$LOCK_FILE" \
        AP_SYSUSERS_ROOT="$SYSROOT_E2E" CARGO_TARGET_DIR="$SYS_TARGET_DIR" \
        bash "$SYS_INSTALL" install "$SYS_COMMIT" >"$TMP_ROOT/sys_e2e2.out" 2>"$TMP_ROOT/sys_e2e2.err" \
        && [[ "$(sha256sum "$SYSROOT_E2E/etc/passwd" "$SYSROOT_E2E/etc/group")" == "$E2E_SNAP1" ]]; then
        report ok sysusers_install_idempotent
      else
        report FAIL sysusers_install_idempotent
      fi
    else
      report FAIL sysusers_install_ok
    fi
  fi

  # A verified file instead of a build (specs/ap/deliver.md R89): no cargo is called, and the backup, the
  # version check and the accounts are those of a build.
  # spec: specs/ap/deliver.md#R89
  FILE_AP="$TMP_ROOT/release-ap"
  FILE_DIR="$TMP_ROOT/file-install"
  FILE_BACKUPS="$TMP_ROOT/file-backups"
  mkdir -p "$FILE_DIR" "$FILE_BACKUPS" "$TMP_ROOT/no-cargo" "$TMP_ROOT/sysroot-file/etc"
  printf '#!/bin/sh\ntouch "%s"\nexit 1\n' "$TMP_ROOT/cargo-was-called" >"$TMP_ROOT/no-cargo/cargo"
  chmod +x "$TMP_ROOT/no-cargo/cargo"
  install_file() {
    env PATH="$TMP_ROOT/no-cargo:$PATH" \
      AP_INSTALL_DIR="$FILE_DIR" AP_BACKUP_DIR="$FILE_BACKUPS" \
      AP_INSTALL_BUILD_DIR="$SYS_BUILD_DIR" AP_INSTALL_LOCK="$LOCK_FILE" \
      AP_SYSUSERS_BIN="$FAKE_BIN/record-sysusers" AP_SYSUSERS_ROOT="$TMP_ROOT/sysroot-file" \
      CARGO_TARGET_DIR="$SYS_TARGET_DIR" bash "$SYS_INSTALL" install "$SYS_COMMIT" --file "$@"
  }
  cat >"$FAKE_BIN/record-sysusers" <<'EOF'
#!/usr/bin/env bash
cp "$FAKE_ACCOUNTS"/* "${1#--root=}/etc/"
EOF
  chmod +x "$FAKE_BIN/record-sysusers"
  export FAKE_ACCOUNTS="$TMP_ROOT/accounts"
  mkdir -p "$FAKE_ACCOUNTS"
  printf 'ap-rule:x:970:970:agent-platform rule engine:/nonexistent:/usr/sbin/nologin\nap-stage:x:971:971:agent-platform stage runner:/nonexistent:/usr/sbin/nologin\nkcpalantir-feed:x:972:972:kcpalantir.tech read-only PG17 feed publisher:/nonexistent:/usr/sbin/nologin\n' >"$FAKE_ACCOUNTS/passwd"
  printf 'ap-rule:x:970:\nap-stage:x:971:\nkcpalantir-feed:x:972:\n' >"$FAKE_ACCOUNTS/group"
  make_fake_ap "$FILE_DIR/ap" "$PREV_COMMIT"
  FILE_PREV_SHA="$(sha256sum "$FILE_DIR/ap" | awk '{print $1}')"
  make_fake_ap "$FILE_AP" "$SYS_COMMIT"
  FILE_SHA="$(sha256sum "$FILE_AP" | awk '{print $1}')"
  make_fake_ap "$TMP_ROOT/release-other" "$PREV_COMMIT"
  ln -s "$FILE_AP" "$TMP_ROOT/release-link"
  expect_refusal file_digest_differs file_digest_differs install_file "$FILE_AP" "$FILE_PREV_SHA"
  expect_refusal file_is_a_link invalid_file install_file "$TMP_ROOT/release-link" "$FILE_SHA"
  expect_refusal file_is_missing invalid_file install_file "$TMP_ROOT/absent" "$FILE_SHA"
  expect_refusal file_empty_args invalid_file install_file "" ""
  expect_refusal file_without_digest install_requires_expected_commit install_file "$FILE_AP"
  expect_refusal file_of_another_commit staged_version_mismatch install_file "$TMP_ROOT/release-other" \
    "$(sha256sum "$TMP_ROOT/release-other" | awk '{print $1}')"
  if [[ "$(sha256sum "$FILE_DIR/ap" | awk '{print $1}')" == "$FILE_PREV_SHA" ]] \
    && [[ -z "$(find "$FILE_DIR" -name '.ap.install.*' -print -quit)" ]]; then
    report ok file_refusals_preserve_installed
  else
    report FAIL file_refusals_preserve_installed
  fi
  cp "$FILE_AP" "$TMP_ROOT/-release-ap"
  if (cd "$TMP_ROOT" && install_file "-release-ap" "$FILE_SHA") >"$TMP_ROOT/file_dash.out" 2>"$TMP_ROOT/file_dash.err" \
    && [[ "$(sha256sum "$FILE_DIR/ap" | awk '{print $1}')" == "$FILE_SHA" ]]; then
    report ok file_install_dash_prefixed_name
  else
    cat "$TMP_ROOT/file_dash.err"
    report FAIL file_install_dash_prefixed_name
  fi
  make_fake_ap "$FILE_DIR/ap" "$PREV_COMMIT"
  FILE_PREV_SHA="$(sha256sum "$FILE_DIR/ap" | awk '{print $1}')"
  if install_file "$FILE_AP" "$FILE_SHA" >"$TMP_ROOT/file_ok.out" 2>"$TMP_ROOT/file_ok.err" \
    && [[ "$(sha256sum "$FILE_DIR/ap" | awk '{print $1}')" == "$FILE_SHA" && -x "$FILE_DIR/ap" ]] \
    && [[ "$(sha256sum "$FILE_BACKUPS/ap.before-${FILE_PREV_SHA:0:7}" | awk '{print $1}')" == "$FILE_PREV_SHA" ]] \
    && [[ ! -e "$TMP_ROOT/cargo-was-called" ]]; then
    report ok file_install_without_a_build
  else
    cat "$TMP_ROOT/file_ok.err"
    report FAIL file_install_without_a_build
  fi

  # Reset installed ap to verify refusal cases leave it untouched with no staged temp file.
  check_prev_intact() {
    local name="$1"
    local after_sha=""
    local leftovers=""
    after_sha="$(sha256sum "$SYS_INSTALL_DIR/ap" | awk '{print $1}')"
    leftovers="$(find "$SYS_INSTALL_DIR" -maxdepth 1 -name '.ap.install.*' -print -quit)"
    if [[ "$after_sha" == "$PREV_SHA" && -z "$leftovers" ]]; then
      report ok "${name}_preserves_installed"
    else
      report FAIL "${name}_preserves_installed"
    fi
  }

  make_fake_ap "$SYS_INSTALL_DIR/ap" "$PREV_COMMIT"
  PREV_SHA="$(sha256sum "$SYS_INSTALL_DIR/ap" | awk '{print $1}')"
  SYSROOT_REFUSE="$TMP_ROOT/sysroot-refuse"
  mkdir -p "$SYSROOT_REFUSE/etc"

  expect_refusal sysusers_unavailable sysusers_unavailable \
    env PATH="$FAKE_BIN:$PATH" FAKE_AP_COMMIT="$SYS_COMMIT" \
    AP_INSTALL_DIR="$SYS_INSTALL_DIR" AP_BACKUP_DIR="$SYS_BACKUP_DIR" \
    AP_INSTALL_BUILD_DIR="$SYS_BUILD_DIR" AP_INSTALL_LOCK="$LOCK_FILE" \
    AP_SYSUSERS_BIN="$TMP_ROOT/no-such-sysusers" AP_SYSUSERS_ROOT="$SYSROOT_REFUSE" \
    CARGO_TARGET_DIR="$SYS_TARGET_DIR" bash "$SYS_INSTALL" install "$SYS_COMMIT"
  check_prev_intact sysusers_unavailable

  expect_refusal sysusers_failed sysusers_failed \
    env PATH="$FAKE_BIN:$PATH" FAKE_AP_COMMIT="$SYS_COMMIT" \
    AP_INSTALL_DIR="$SYS_INSTALL_DIR" AP_BACKUP_DIR="$SYS_BACKUP_DIR" \
    AP_INSTALL_BUILD_DIR="$SYS_BUILD_DIR" AP_INSTALL_LOCK="$LOCK_FILE" \
    AP_SYSUSERS_BIN="$FAKE_BIN/fail-sysusers" AP_SYSUSERS_ROOT="$SYSROOT_REFUSE" \
    CARGO_TARGET_DIR="$SYS_TARGET_DIR" bash "$SYS_INSTALL" install "$SYS_COMMIT"
  check_prev_intact sysusers_failed

  expect_refusal sysusers_post_verify_failed sysusers_verify_failed \
    env PATH="$FAKE_BIN:$PATH" FAKE_AP_COMMIT="$SYS_COMMIT" \
    AP_INSTALL_DIR="$SYS_INSTALL_DIR" AP_BACKUP_DIR="$SYS_BACKUP_DIR" \
    AP_INSTALL_BUILD_DIR="$SYS_BUILD_DIR" AP_INSTALL_LOCK="$LOCK_FILE" \
    AP_SYSUSERS_BIN="$FAKE_BIN/noop-sysusers" AP_SYSUSERS_ROOT="$SYSROOT_REFUSE" \
    CARGO_TARGET_DIR="$SYS_TARGET_DIR" bash "$SYS_INSTALL" install "$SYS_COMMIT"
  check_prev_intact sysusers_post_verify_failed

  expect_refusal sysusers_invalid_root sysusers_invalid_root \
    env PATH="$FAKE_BIN:$PATH" FAKE_AP_COMMIT="$SYS_COMMIT" \
    AP_INSTALL_DIR="$SYS_INSTALL_DIR" AP_BACKUP_DIR="$SYS_BACKUP_DIR" \
    AP_INSTALL_BUILD_DIR="$SYS_BUILD_DIR" AP_INSTALL_LOCK="$LOCK_FILE" \
    AP_SYSUSERS_BIN="$FAKE_BIN/noop-sysusers" AP_SYSUSERS_ROOT="relative/root" \
    CARGO_TARGET_DIR="$SYS_TARGET_DIR" bash "$SYS_INSTALL" install "$SYS_COMMIT"
  check_prev_intact sysusers_invalid_root

  SYSROOT_CONFLICT="$TMP_ROOT/sysroot-conflict"
  mkdir -p "$SYSROOT_CONFLICT/etc"
  printf 'other:x:970:970::/nonexistent:/usr/sbin/nologin\n' >"$SYSROOT_CONFLICT/etc/passwd"
  printf 'other:x:970:\n' >"$SYSROOT_CONFLICT/etc/group"
  CONFLICT_BEFORE="$(sha256sum "$SYSROOT_CONFLICT/etc/passwd" "$SYSROOT_CONFLICT/etc/group")"
  expect_refusal sysusers_conflict_uid sysusers_conflict \
    env PATH="$FAKE_BIN:$PATH" FAKE_AP_COMMIT="$SYS_COMMIT" \
    AP_INSTALL_DIR="$SYS_INSTALL_DIR" AP_BACKUP_DIR="$SYS_BACKUP_DIR" \
    AP_INSTALL_BUILD_DIR="$SYS_BUILD_DIR" AP_INSTALL_LOCK="$LOCK_FILE" \
    AP_SYSUSERS_BIN="systemd-sysusers" AP_SYSUSERS_ROOT="$SYSROOT_CONFLICT" \
    CARGO_TARGET_DIR="$SYS_TARGET_DIR" bash "$SYS_INSTALL" install "$SYS_COMMIT"
  if [[ "$(sha256sum "$SYSROOT_CONFLICT/etc/passwd" "$SYSROOT_CONFLICT/etc/group")" == "$CONFLICT_BEFORE" ]]; then
    report ok sysusers_conflict_uid_leaves_passwd
  else
    report FAIL sysusers_conflict_uid_leaves_passwd
  fi
  check_prev_intact sysusers_conflict_uid

  SYSROOT_CONFLICT2="$TMP_ROOT/sysroot-conflict2"
  mkdir -p "$SYSROOT_CONFLICT2/etc"
  printf 'ap-rule:x:999:999::/nonexistent:/usr/sbin/nologin\n' >"$SYSROOT_CONFLICT2/etc/passwd"
  printf 'ap-rule:x:999:\n' >"$SYSROOT_CONFLICT2/etc/group"
  expect_refusal sysusers_conflict_user sysusers_conflict \
    env PATH="$FAKE_BIN:$PATH" FAKE_AP_COMMIT="$SYS_COMMIT" \
    AP_INSTALL_DIR="$SYS_INSTALL_DIR" AP_BACKUP_DIR="$SYS_BACKUP_DIR" \
    AP_INSTALL_BUILD_DIR="$SYS_BUILD_DIR" AP_INSTALL_LOCK="$LOCK_FILE" \
    AP_SYSUSERS_BIN="$FAKE_BIN/noop-sysusers" AP_SYSUSERS_ROOT="$SYSROOT_CONFLICT2" \
    CARGO_TARGET_DIR="$SYS_TARGET_DIR" bash "$SYS_INSTALL" install "$SYS_COMMIT"
  check_prev_intact sysusers_conflict_user

  ln -sf /dev/null "$SYS_SCRATCH_REPO/deploy/sysusers.d/agent-platform.conf"
  git -C "$SYS_SCRATCH_REPO" add deploy/sysusers.d/agent-platform.conf
  git -C "$SYS_SCRATCH_REPO" -c user.name=test -c user.email=test@example.invalid -c commit.gpgsign=false commit -q --no-verify -m symlink-conf
  git -C "$SYS_SCRATCH_REPO" update-ref refs/remotes/origin/main HEAD
  SYS_SYM_COMMIT="$(git -C "$SYS_SCRATCH_REPO" rev-parse HEAD)"
  expect_refusal sysusers_symlink_config sysusers_invalid_config \
    env PATH="$FAKE_BIN:$PATH" FAKE_AP_COMMIT="$SYS_SYM_COMMIT" \
    AP_INSTALL_DIR="$SYS_INSTALL_DIR" AP_BACKUP_DIR="$SYS_BACKUP_DIR" \
    AP_INSTALL_BUILD_DIR="$SYS_BUILD_DIR" AP_INSTALL_LOCK="$LOCK_FILE" \
    AP_SYSUSERS_BIN="$FAKE_BIN/noop-sysusers" AP_SYSUSERS_ROOT="$SYSROOT_REFUSE" \
    CARGO_TARGET_DIR="$SYS_TARGET_DIR" bash "$SYS_INSTALL" install "$SYS_SYM_COMMIT"
  check_prev_intact sysusers_symlink_config

  # Backup pruning: after verified install, keep newest 10 ap.before-<7-hex>
  # regular files (including current run's backup); never touch symlinks or
  # non-matching names.
  PRUNE_INSTALL_DIR="$TMP_ROOT/prune-install-dir"
  PRUNE_BACKUP_DIR="$TMP_ROOT/prune-backups"
  PRUNE_TARGET_DIR="$TMP_ROOT/prune-target"
  PRUNE_OUTSIDE="$TMP_ROOT/prune-outside"
  mkdir -p "$PRUNE_INSTALL_DIR" "$PRUNE_BACKUP_DIR" "$PRUNE_TARGET_DIR" "$PRUNE_OUTSIDE"
  printf 'outside-keep\n' >"$PRUNE_OUTSIDE/target"
  make_fake_ap "$PRUNE_INSTALL_DIR/ap" "$PREV_COMMIT"
  PRUNE_PREV_SHA="$(sha256sum "$PRUNE_INSTALL_DIR/ap" | awk '{print $1}')"
  for i in $(seq 1 12); do
    bname="$(printf 'ap.before-%07x' "$i")"
    printf 'old-%s\n' "$i" >"$PRUNE_BACKUP_DIR/$bname"
    touch -d "$(printf '2026-01-01 00:%02d:00 UTC' "$i")" "$PRUNE_BACKUP_DIR/$bname"
  done
  ln -s "$PRUNE_OUTSIDE/target" "$PRUNE_BACKUP_DIR/ap.before-abcdef0"
  printf 'nonhex\n' >"$PRUNE_BACKUP_DIR/ap.before-nothex"
  printf 'eight\n' >"$PRUNE_BACKUP_DIR/ap.before-12345678"

  if env PATH="$FAKE_BIN:$PATH" FAKE_AP_COMMIT="$SYS_SYM_COMMIT" \
    AP_INSTALL_DIR="$PRUNE_INSTALL_DIR" AP_BACKUP_DIR="$PRUNE_BACKUP_DIR" \
    AP_INSTALL_BUILD_DIR="$SYS_BUILD_DIR" AP_INSTALL_LOCK="$LOCK_FILE" \
    AP_SYSUSERS_BIN="$FAKE_BIN/noop-sysusers" AP_SYSUSERS_ROOT="$SYSROOT_REFUSE" \
    CARGO_TARGET_DIR="$PRUNE_TARGET_DIR" bash "$SYS_INSTALL" install "$SYS_SYM_COMMIT" \
    >"$TMP_ROOT/prune.out" 2>"$TMP_ROOT/prune.err"; then
    report FAIL backup_prune_symlink_blocked_unexpected
  fi
  # Reset origin/main to SYS_COMMIT (which has a real non-symlink sysusers conf).
  git -C "$SYS_SCRATCH_REPO" update-ref refs/remotes/origin/main "$SYS_COMMIT"
  if env PATH="$FAKE_BIN:$PATH" FAKE_AP_COMMIT="$SYS_COMMIT" \
    AP_INSTALL_DIR="$PRUNE_INSTALL_DIR" AP_BACKUP_DIR="$PRUNE_BACKUP_DIR" \
    AP_INSTALL_BUILD_DIR="$SYS_BUILD_DIR" AP_INSTALL_LOCK="$LOCK_FILE" \
    AP_SYSUSERS_BIN="systemd-sysusers" AP_SYSUSERS_ROOT="$SYSROOT_E2E" \
    CARGO_TARGET_DIR="$PRUNE_TARGET_DIR" bash "$SYS_INSTALL" install "$SYS_COMMIT" \
    >"$TMP_ROOT/prune_ok.out" 2>"$TMP_ROOT/prune_ok.err"; then
    PRUNE_KEPT="$(find "$PRUNE_BACKUP_DIR" -maxdepth 1 -type f -regextype posix-extended -regex '.*/ap\.before-[0-9a-f]{7}' | wc -l)"
    if [[ "$("$PRUNE_INSTALL_DIR/ap" --version)" == "ap 0.1.0 $SYS_COMMIT" ]] \
      && [[ "$PRUNE_KEPT" -eq 10 ]] \
      && [[ -f "$PRUNE_BACKUP_DIR/ap.before-${PRUNE_PREV_SHA:0:7}" ]] \
      && [[ -f "$PRUNE_BACKUP_DIR/ap.before-000000c" ]] \
      && [[ -f "$PRUNE_BACKUP_DIR/ap.before-0000004" ]] \
      && [[ ! -e "$PRUNE_BACKUP_DIR/ap.before-0000003" ]] \
      && [[ ! -e "$PRUNE_BACKUP_DIR/ap.before-0000002" ]] \
      && [[ ! -e "$PRUNE_BACKUP_DIR/ap.before-0000001" ]] \
      && [[ -L "$PRUNE_BACKUP_DIR/ap.before-abcdef0" ]] \
      && [[ -f "$PRUNE_OUTSIDE/target" ]] \
      && [[ -f "$PRUNE_BACKUP_DIR/ap.before-nothex" ]] \
      && [[ -f "$PRUNE_BACKUP_DIR/ap.before-12345678" ]]; then
      report ok backup_prune_keeps_newest_10_and_skips_links
    else
      report FAIL backup_prune_keeps_newest_10_and_skips_links
    fi
  else
    report FAIL backup_prune_keeps_newest_10_and_skips_links
  fi

  # Older protected backup reserves its slot so total kept is strictly 10.
  PRUNE_OLDER_INSTALL="$TMP_ROOT/prune-older-install"
  PRUNE_OLDER_BACKUP="$TMP_ROOT/prune-older-backups"
  mkdir -p "$PRUNE_OLDER_INSTALL" "$PRUNE_OLDER_BACKUP"
  make_fake_ap "$PRUNE_OLDER_INSTALL/ap" "$PREV_COMMIT"
  OLDER_PREV_SHA="$(sha256sum "$PRUNE_OLDER_INSTALL/ap" | awk '{print $1}')"
  for i in $(seq 1 12); do
    bname="$(printf 'ap.before-%07x' "$i")"
    printf 'future-%s\n' "$i" >"$PRUNE_OLDER_BACKUP/$bname"
    touch -d "$(printf '2027-01-01 00:%02d:00 UTC' "$i")" "$PRUNE_OLDER_BACKUP/$bname"
  done
  if env PATH="$FAKE_BIN:$PATH" FAKE_AP_COMMIT="$SYS_COMMIT" \
    AP_INSTALL_DIR="$PRUNE_OLDER_INSTALL" AP_BACKUP_DIR="$PRUNE_OLDER_BACKUP" \
    AP_INSTALL_BUILD_DIR="$SYS_BUILD_DIR" AP_INSTALL_LOCK="$LOCK_FILE" \
    AP_SYSUSERS_BIN="systemd-sysusers" AP_SYSUSERS_ROOT="$SYSROOT_E2E" \
    CARGO_TARGET_DIR="$PRUNE_TARGET_DIR" bash "$SYS_INSTALL" install "$SYS_COMMIT" \
    >"$TMP_ROOT/prune_older.out" 2>"$TMP_ROOT/prune_older.err"; then
    OLDER_KEPT="$(find "$PRUNE_OLDER_BACKUP" -maxdepth 1 -type f -regextype posix-extended -regex '.*/ap\.before-[0-9a-f]{7}' | wc -l)"
    if [[ "$OLDER_KEPT" -eq 10 ]] \
      && [[ -f "$PRUNE_OLDER_BACKUP/ap.before-${OLDER_PREV_SHA:0:7}" ]] \
      && [[ -f "$PRUNE_OLDER_BACKUP/ap.before-000000c" ]] \
      && [[ -f "$PRUNE_OLDER_BACKUP/ap.before-0000004" ]] \
      && [[ ! -e "$PRUNE_OLDER_BACKUP/ap.before-0000003" ]] \
      && [[ ! -e "$PRUNE_OLDER_BACKUP/ap.before-0000002" ]] \
      && [[ ! -e "$PRUNE_OLDER_BACKUP/ap.before-0000001" ]]; then
      report ok backup_prune_older_protected_keeps_strictly_10
    else
      report FAIL backup_prune_older_protected_keeps_strictly_10
    fi
  else
    report FAIL backup_prune_older_protected_keeps_strictly_10
  fi

  # Equal-mtime ap.before-<7hex> pruning breaks ties deterministically by name desc.
  PRUNE_TIE_INSTALL="$TMP_ROOT/prune-tie-install"
  PRUNE_TIE_BACKUP="$TMP_ROOT/prune-tie-backups"
  mkdir -p "$PRUNE_TIE_INSTALL" "$PRUNE_TIE_BACKUP"
  make_fake_ap "$PRUNE_TIE_INSTALL/ap" "$PREV_COMMIT"
  TIE_PREV_SHA="$(sha256sum "$PRUNE_TIE_INSTALL/ap" | awk '{print $1}')"
  for i in $(seq 1 12); do
    bname="$(printf 'ap.before-%07x' "$i")"
    printf 'tie-%s\n' "$i" >"$PRUNE_TIE_BACKUP/$bname"
    touch -d "2027-06-01 00:00:00 UTC" "$PRUNE_TIE_BACKUP/$bname"
  done
  if env PATH="$FAKE_BIN:$PATH" FAKE_AP_COMMIT="$SYS_COMMIT" \
    AP_INSTALL_DIR="$PRUNE_TIE_INSTALL" AP_BACKUP_DIR="$PRUNE_TIE_BACKUP" \
    AP_INSTALL_BUILD_DIR="$SYS_BUILD_DIR" AP_INSTALL_LOCK="$LOCK_FILE" \
    AP_SYSUSERS_BIN="systemd-sysusers" AP_SYSUSERS_ROOT="$SYSROOT_E2E" \
    CARGO_TARGET_DIR="$PRUNE_TARGET_DIR" bash "$SYS_INSTALL" install "$SYS_COMMIT" \
    >"$TMP_ROOT/prune_tie.out" 2>"$TMP_ROOT/prune_tie.err"; then
    TIE_KEPT="$(find "$PRUNE_TIE_BACKUP" -maxdepth 1 -type f -regextype posix-extended -regex '.*/ap\.before-[0-9a-f]{7}' | wc -l)"
    if [[ "$TIE_KEPT" -eq 10 ]] \
      && [[ -f "$PRUNE_TIE_BACKUP/ap.before-${TIE_PREV_SHA:0:7}" ]] \
      && [[ -f "$PRUNE_TIE_BACKUP/ap.before-000000c" ]] \
      && [[ -f "$PRUNE_TIE_BACKUP/ap.before-0000004" ]] \
      && [[ ! -e "$PRUNE_TIE_BACKUP/ap.before-0000003" ]] \
      && [[ ! -e "$PRUNE_TIE_BACKUP/ap.before-0000002" ]] \
      && [[ ! -e "$PRUNE_TIE_BACKUP/ap.before-0000001" ]]; then
      report ok backup_prune_equal_mtime_deterministic
    else
      report FAIL backup_prune_equal_mtime_deterministic
    fi
  else
    report FAIL backup_prune_equal_mtime_deterministic
  fi
fi

# backup mode: creates fsynced backup + SHA-256 readback without mutating installed binary,
# and refuses when AP_INSTALL_LOCK is busy or installed binary is missing.
BACKUP_MODE_DIR="$TMP_ROOT/backup-mode-install"
BACKUP_MODE_BK="$TMP_ROOT/backup-mode-bk"
mkdir -p "$BACKUP_MODE_DIR" "$BACKUP_MODE_BK"
make_fake_ap "$BACKUP_MODE_DIR/ap" dddddddddddddddddddddddddddddddddddddddd
BM_SRC_SHA="$(sha256sum "$BACKUP_MODE_DIR/ap" | awk '{print $1}')"
if env AP_INSTALL_DIR="$BACKUP_MODE_DIR" AP_BACKUP_DIR="$BACKUP_MODE_BK" AP_INSTALL_LOCK="$LOCK_FILE" bash "$INSTALL_SCRIPT" backup >"$TMP_ROOT/backup_mode.out" 2>"$TMP_ROOT/backup_mode.err"; then
  BM_PATH="$(sed -n 's/^backup=//p' "$TMP_ROOT/backup_mode.out")"
  BM_OUT_SHA="$(sed -n 's/^sha256=//p' "$TMP_ROOT/backup_mode.out")"
  if [[ -f "$BM_PATH" && "$BM_OUT_SHA" == "$BM_SRC_SHA" && "$(sha256sum "$BM_PATH" | awk '{print $1}')" == "$BM_SRC_SHA" && "$(sha256sum "$BACKUP_MODE_DIR/ap" | awk '{print $1}')" == "$BM_SRC_SHA" ]]; then
    report ok backup_mode_creates_verified_copy
  else
    report FAIL backup_mode_creates_verified_copy
  fi
else
  report FAIL backup_mode_creates_verified_copy
fi

expect_refusal backup_mode_missing_binary installed_binary_missing \
  env AP_INSTALL_DIR="$TMP_ROOT/backup-empty" AP_BACKUP_DIR="$BACKUP_MODE_BK" AP_INSTALL_LOCK="$LOCK_FILE" bash -c 'mkdir -p "$AP_INSTALL_DIR" && exec bash "$1" backup' _ "$INSTALL_SCRIPT"

BM_HOLDER_READY="$TMP_ROOT/bm_holder.ready"
( exec 8>"$LOCK_FILE"; flock 8; printf 'ready\n' >"$BM_HOLDER_READY"; sleep 5 ) &
BM_HOLDER_PID=$!
for _ in 1 2 3 4 5 6 7 8 9 10; do
  [[ -f "$BM_HOLDER_READY" ]] && break
  sleep 0.1
done
expect_refusal backup_mode_install_busy install_busy \
  env AP_INSTALL_DIR="$BACKUP_MODE_DIR" AP_BACKUP_DIR="$BACKUP_MODE_BK" AP_INSTALL_LOCK="$LOCK_FILE" bash "$INSTALL_SCRIPT" --backup-only
kill "$BM_HOLDER_PID" 2>/dev/null || true
wait "$BM_HOLDER_PID" 2>/dev/null || true

if [[ "$FAILURES" -ne 0 ]]; then
  exit 1
fi
