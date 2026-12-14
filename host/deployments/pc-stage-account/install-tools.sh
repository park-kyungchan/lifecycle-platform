#!/usr/bin/env bash
# Places bun and gh (pinned versions, pinned sha256 of the extracted binary) in
# $HOME/.local/bin of the account that runs it, reads back what that account
# resolves for claude, agy, codex, bun and gh, and undoes only what it placed.
#
#   install-tools.sh install | readback | undo
#   install-tools.sh align claude=<v> agy=<v> codex=<v>
#
# align brings each named CLI of this home to <v> through its vendor's own
# versioned install, keeping a copy of every path it replaces under
# $HOME/.local/share/ap-tools/kept (manifest K line) that undo moves back. A CLI
# that resolves outside $HOME is reported and not changed.
#
# It writes only $HOME/.local, $HOME/.local/bin, files in $HOME/.local/bin, the
# files the vendor installers place, the manifest $HOME/.ap-tools-placed and one
# temporary directory. It never writes ~/.profile, and holds no credential and
# no root step.
#
# AP_TOOLS_PINS  file of "<tool> <version> <sha256>" lines replacing the pins
# AP_TOOLS_BASE  directory or URL holding the asset files (and, for align,
#                install-claude.sh, install-agy.sh and the codex asset with its
#                .sha256), else the vendors' releases
# AP_TOOLS_PATH  the rest of PATH readback uses after $HOME/.local/bin
set -euo pipefail

usage() { printf 'usage: %s install|readback|undo|align claude=<v> agy=<v> codex=<v>\n' "${0##*/}" >&2; exit 64; }
[ "$#" -ge 1 ] || usage
mode=$1
case "$mode" in
  install | readback | undo) [ "$#" -eq 1 ] || usage ;;
  align)
    shift
    [ "$#" -ge 1 ] || usage
    align_tools=() align_versions=()
    last=0
    for arg in "$@"; do
      name=${arg%%=*}
      version=${arg#*=}
      case "$name" in claude) rank=1 ;; agy) rank=2 ;; codex) rank=3 ;; *) usage ;; esac
      [ "$rank" -gt "$last" ] || usage
      last=$rank
      [[ "$arg" == *=* ]] || usage
      [[ "$version" =~ ^[0-9]+(\.[0-9]+){1,3}$ ]] || usage
      align_tools+=("$name")
      align_versions+=("$version")
    done
    ;;
  *) usage ;;
esac

# The installer page of agy (https://antigravity.google/docs/install.md) was not
# readable when this was written, so the URL stays empty.
AGY_INSTALLER=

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

resolve() { # tool -> first path the account resolves, or nothing
  local path
  path=$(env -i HOME="$HOME" PATH="$HOME/.local/bin:${AP_TOOLS_PATH:-/usr/local/bin:/usr/bin:/bin}" /bin/sh -c '[ -r "$HOME/.profile" ] && . "$HOME/.profile" >/dev/null 2>&1; command -v "$1"' sh "$1" </dev/null || true)
  printf '%s' "${path%%$'\n'*}"
}

version_line() { # path -> first line of its --version
  { "$1" --version </dev/null 2>&1 || true; } | sed -n 1p
}

readback() {
  local rc=0 tool path line pin pname pversion psha
  for tool in claude agy codex bun gh; do
    path=$(resolve "$tool")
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
    line=$(version_line "$path")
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

holds_version() { # tool version
  local path
  path=$(resolve "$1")
  [ -n "$path" ] && version_line "$path" | grep -qwF -- "$2"
}

codex_asset=codex-x86_64-unknown-linux-musl.tar.gz

align_url() { # file version
  if [ -n "${AP_TOOLS_BASE:-}" ]; then
    printf '%s/%s' "${AP_TOOLS_BASE%/}" "$1"
    return
  fi
  case "$1" in
    install-claude.sh) printf 'https://claude.ai/install.sh' ;;
    install-agy.sh) printf '%s' "$AGY_INSTALLER" ;;
    *) printf 'https://github.com/openai/codex/releases/download/rust-v%s/%s' "$2" "$1" ;;
  esac
}

align_prepare() { # tool path: dirs, temp directory, kept copy, K line
  local tool=$1 path=$2 kept d
  if [ ! -d "$localdir" ]; then mkdir "$localdir"; record "D $localdir"; fi
  if [ -z "${tmp:-}" ]; then
    tmp=$(mktemp -d -p "$localdir")
    trap 'rm -rf "$tmp"' EXIT
  fi
  [ -n "$path" ] || return 0
  for d in "$localdir/share" "$localdir/share/ap-tools" "$localdir/share/ap-tools/kept"; do
    if [ ! -d "$d" ]; then mkdir "$d"; record "D $d"; fi
  done
  kept=$localdir/share/ap-tools/kept/$tool.$$
  cp -aL "$path" "$kept"
  record "K $path $kept"
}

align_codex() { # version path
  local version=$1 path=$2 sum want work="$tmp/codex.work"
  mkdir "$work"
  curl -fsSL -o "$work/$codex_asset" "$(align_url "$codex_asset" "$version")" </dev/null || return 1
  if curl -fsSL -o "$work/$codex_asset.sha256" "$(align_url "$codex_asset.sha256" "$version")" </dev/null 2>/dev/null; then
    want=$(sed -n 1p "$work/$codex_asset.sha256" | cut -d' ' -f1)
    sum=$(sha256sum "$work/$codex_asset" | cut -d' ' -f1)
    if [ -z "$want" ] || [ "$want" != "$sum" ]; then
      printf 'install-tools: codex: digest %s is not the published one, nothing placed\n' "$sum" >&2
      return 1
    fi
  else
    printf 'unchecked codex\n'
  fi
  tar -xzf "$work/$codex_asset" -C "$work" codex-x86_64-unknown-linux-musl || return 1
  if [ -n "$path" ]; then
    install -m 755 "$work/codex-x86_64-unknown-linux-musl" "$path"
  else
    if [ ! -d "$bindir" ]; then mkdir "$bindir"; record "D $bindir"; fi
    install -m 755 "$work/codex-x86_64-unknown-linux-musl" "$bindir/codex"
    record "F $bindir/codex"
  fi
}

align_script() { # tool version path: claude and agy installers
  local tool=$1 version=$2 path=$3 file="install-$1.sh" new
  curl -fsSL -o "$tmp/$file" "$(align_url "$file" "$version")" </dev/null || return 1
  bash "$tmp/$file" "$version" </dev/null || return 1
  if [ -z "$path" ]; then
    new=$(resolve "$tool")
    [ -z "$new" ] || record "F $new"
  fi
}

align() {
  local i tool version path rc=0
  for i in "${!align_tools[@]}"; do
    tool=${align_tools[$i]}
    version=${align_versions[$i]}
    path=$(resolve "$tool")
    if [ -n "$path" ]; then
      case "$path" in
        "$HOME"/*) ;;
        *) printf 'outside %s %s (not changed)\n' "$tool" "$path"; continue ;;
      esac
      if version_line "$path" | grep -qwF -- "$version"; then continue; fi
    fi
    if [ "$tool" = agy ] && [ -z "${AP_TOOLS_BASE:-}" ] && [ -z "$AGY_INSTALLER" ]; then
      printf 'agy installer unknown\n' >&2
      exit 2
    fi
    align_prepare "$tool" "$path"
    if [ "$tool" = codex ]; then
      align_codex "$version" "$path" || { printf 'install-tools: %s: fetch or install failed\n' "$tool" >&2; rc=1; }
    else
      align_script "$tool" "$version" "$path" || { printf 'install-tools: %s: fetch or installer failed\n' "$tool" >&2; rc=1; }
    fi
  done
  readback || true
  for i in "${!align_tools[@]}"; do
    holds_version "${align_tools[$i]}" "${align_versions[$i]}" || rc=1
  done
  return "$rc"
}

undo() {
  local kind path line copy
  if [ ! -f "$manifest" ]; then
    printf 'nothing placed\n'
    return 0
  fi
  while IFS= read -r line; do
    kind=${line%% *}
    path=${line#? }
    if [ "$kind" = K ]; then
      copy=${path##* }
      path=${path% *}
      case "$path" in "$HOME"/*) ;; *) printf 'install-tools: manifest path outside %s: %s\n' "$HOME" "$path" >&2; return 1 ;; esac
      case "$copy" in "$localdir"/*) ;; *) printf 'install-tools: manifest path outside %s: %s\n' "$localdir" "$copy" >&2; return 1 ;; esac
    elif [ "$kind" = F ]; then
      case "$path" in "$HOME"/*) ;; *) printf 'install-tools: manifest path outside %s: %s\n' "$HOME" "$path" >&2; return 1 ;; esac
    else
      case "$path" in "$localdir" | "$localdir"/*) ;; *) printf 'install-tools: manifest path outside %s: %s\n' "$localdir" "$path" >&2; return 1 ;; esac
    fi
    case "$kind" in
      K)
        # A copy that is gone was already moved back by an undo that stopped later.
        if [ -e "$copy" ] || [ -L "$copy" ]; then
          rm -rf "$path"
          mv "$copy" "$path"
        fi
        ;;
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
  align) load_pins; align ;;
esac
