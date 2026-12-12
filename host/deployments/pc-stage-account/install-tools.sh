#!/usr/bin/env bash
# Places bun and gh (pinned versions, pinned sha256 of the extracted binary) in
# $HOME/.local/bin of the account that runs it, reads back what that account
# resolves for claude, agy, codex, bun and gh, and undoes only what it placed.
#
#   install-tools.sh install | readback | undo
#
# It writes only $HOME/.local, $HOME/.local/bin, files in $HOME/.local/bin, the
# manifest $HOME/.ap-tools-placed and one temporary directory. It never writes
# ~/.profile, and holds no credential and no root step.
#
# AP_TOOLS_PINS  file of "<tool> <version> <sha256>" lines replacing the pins
# AP_TOOLS_BASE  directory or URL holding the asset files, else the vendors' releases
# AP_TOOLS_PATH  the rest of PATH readback uses after $HOME/.local/bin
set -euo pipefail

usage() { printf 'usage: %s install|readback|undo\n' "${0##*/}" >&2; exit 64; }
[ "$#" -eq 1 ] || usage
mode=$1
case "$mode" in install | readback | undo) ;; *) usage ;; esac

PINS_DEFAULT='bun 1.4.3 7ce7d6b654eddeec20afddf2396317fba6dc19ab52788a27e894e1806bf8f24b
gh 2.102.0 7469124f706944133d6a169691dd1c6c3511b12e85878d255e044e2948df4c9b'

bindir=$HOME/.local/bin
localdir=$HOME/.local
manifest=$HOME/.ap-tools-placed

pins=()
load_pins() {
  local text line name version sha extra
  if [ -n "${AP_TOOLS_PINS:-}" ]; then text=$(cat "$AP_TOOLS_PINS"); else text=$PINS_DEFAULT; fi
  while IFS= read -r line; do
    case "$line" in '' | '#'*) continue ;; esac
    read -r name version sha extra <<<"$line"
    if [ -z "$sha" ] || [ -n "$extra" ] || { [ "$name" != bun ] && [ "$name" != gh ]; }; then
      printf 'install-tools: bad pin line: %s\n' "$line" >&2
      exit 64
    fi
    pins+=("$name $version $sha")
  done <<<"$text"
}

readback() {
  local rc=0 tool path line pin pname pversion psha
  for tool in claude agy codex bun gh; do
    path=$(env -i HOME="$HOME" PATH="$HOME/.local/bin:${AP_TOOLS_PATH:-/usr/local/bin:/usr/bin:/bin}" /bin/sh -c '[ -r "$HOME/.profile" ] && . "$HOME/.profile" >/dev/null 2>&1; command -v "$1"' sh "$tool" </dev/null || true)
    path=${path%%$'\n'*}
    psha=
    for pin in "${pins[@]}"; do
      read -r pname pversion psha <<<"$pin"
      [ "$pname" = "$tool" ] && break
      psha=
    done
    if [ -z "$path" ]; then
      printf '%s missing\n' "$tool"
      [ -z "$psha" ] || rc=1
      continue
    fi
    line=$({ "$path" --version </dev/null 2>&1 || true; } | sed -n 1p)
    printf '%s %s %s\n' "$tool" "$line" "$path"
    if [ -n "$psha" ] && [ "$(sha256sum "$path" | cut -d' ' -f1)" != "$psha" ]; then rc=1; fi
  done
  return "$rc"
}

asset_name() { # tool version
  case "$1" in
    bun) printf 'bun-linux-x64.zip' ;;
    gh) printf 'gh_%s_linux_amd64.tar.gz' "$2" ;;
  esac
}

asset_url() { # tool version
  if [ -n "${AP_TOOLS_BASE:-}" ]; then
    printf '%s/%s' "${AP_TOOLS_BASE%/}" "$(asset_name "$1" "$2")"
    return
  fi
  case "$1" in
    bun) printf 'https://github.com/oven-sh/bun/releases/download/bun-v%s/bun-linux-x64.zip' "$2" ;;
    gh) printf 'https://github.com/cli/cli/releases/download/v%s/gh_%s_linux_amd64.tar.gz' "$2" "$2" ;;
  esac
}

record() { printf '%s\n' "$1" >>"$manifest"; }

make_dirs() {
  if [ ! -d "$localdir" ]; then mkdir "$localdir"; record "D $localdir"; fi
  if [ ! -d "$bindir" ]; then mkdir "$bindir"; record "D $bindir"; fi
}

# Fetch and extract one tool's binary into $tmp/<tool>.bin; prints nothing.
fetch_binary() { # tool version
  local tool=$1 version=$2 work="$tmp/$1.work"
  mkdir "$work"
  curl -fsSL -o "$work/$(asset_name "$tool" "$version")" "$(asset_url "$tool" "$version")" </dev/null || return 1
  case "$tool" in
    bun)
      python3 -I -c 'import sys, zipfile
with zipfile.ZipFile(sys.argv[1]) as z, open(sys.argv[3], "wb") as out:
    out.write(z.read(sys.argv[2]))' "$work/bun-linux-x64.zip" bun-linux-x64/bun "$tmp/$tool.bin" || return 1
      ;;
    gh)
      mkdir "$work/x"
      tar -xzf "$work/gh_${version}_linux_amd64.tar.gz" -C "$work/x" "gh_${version}_linux_amd64/bin/gh" || return 1
      cp "$work/x/gh_${version}_linux_amd64/bin/gh" "$tmp/$tool.bin" || return 1
      ;;
  esac
}

install_tools() {
  local pin tool version sha got name names rc=0
  for pin in "${pins[@]}"; do
    read -r tool version sha <<<"$pin"
    names=("$tool")
    [ "$tool" != bun ] || names+=(bunx)
    for name in "${names[@]}"; do
      if [ -e "$bindir/$name" ] || [ -L "$bindir/$name" ]; then
        printf 'install-tools: %s exists, nothing written\n' "$bindir/$name" >&2
        exit 3
      fi
    done
  done
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  for pin in "${pins[@]}"; do
    read -r tool version sha <<<"$pin"
    if ! fetch_binary "$tool" "$version"; then
      printf 'install-tools: %s: fetch or extract failed\n' "$tool" >&2
      rc=1
      continue
    fi
    got=$(sha256sum "$tmp/$tool.bin" | cut -d' ' -f1)
    if [ "$got" != "$sha" ]; then
      printf 'install-tools: %s: digest %s is not the pin, nothing placed\n' "$tool" "$got" >&2
      rc=1
      continue
    fi
    make_dirs
    install -m 755 "$tmp/$tool.bin" "$bindir/$tool"
    record "F $bindir/$tool"
    if [ "$tool" = bun ]; then
      ln -s bun "$bindir/bunx"
      record "F $bindir/bunx"
    fi
  done
  local rb=0
  readback || rb=$?
  if [ "$rc" -ne 0 ]; then return 1; fi
  return "$rb"
}

undo() {
  local kind path line
  if [ ! -f "$manifest" ]; then
    printf 'nothing placed\n'
    return 0
  fi
  while IFS= read -r line; do
    kind=${line%% *}
    path=${line#? }
    case "$path" in "$localdir" | "$localdir"/*) ;; *) printf 'install-tools: manifest path outside %s: %s\n' "$localdir" "$path" >&2; return 1 ;; esac
    case "$kind" in
      F) rm -f "$path" ;;
      D)
        [ -d "$path" ] || continue
        rmdir "$path" || { printf 'install-tools: cannot remove %s, manifest kept\n' "$path" >&2; return 1; }
        ;;
      *) printf 'install-tools: bad manifest line: %s\n' "$line" >&2; return 1 ;;
    esac
  done < <(tac "$manifest")
  rm -f "$manifest"
}

case "$mode" in
  install) load_pins; install_tools ;;
  readback) load_pins; readback ;;
  undo) undo ;;
esac
