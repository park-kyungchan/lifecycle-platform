#!/bin/sh
# The build and the check of a check worker (host/deployments/pc-account/README.md): a machine that
# runs the checks of `ap check` and holds no credential of the platform. Ubuntu 24.04 or later on
# x86_64, native or WSL.
#   sh bootstrap-worker.sh [verify]   read only: one line for each difference, as JSON; exit 0 or 1
#   sh bootstrap-worker.sh install    as root, once on the new machine; safe to run again
# verify runs as the account apcheck or as root, also from standard input:
#   tailscale ssh apcheck@ap-checks sh -s verify < host/bootstrap-worker.sh
# The engine is not placed here: delivery pushes it (deploy/README.md, "The PC checks engine").
# WORKER_NAME is the tailnet name that install asks for (default ap-checks). AP_ROOT is a prefix
# that verify puts before the system files it reads, for the tests; install ignores it.
set -u

account=apcheck
home_wanted=/home/apcheck
tag=tag:ap-checks
packages="build-essential git bubblewrap python3 curl ca-certificates unzip poppler-utils tailscale"
programs="bash git tar flock timeout nice setsid find python3 bwrap gcc"
# The pins. ci/test_bootstrap_worker.py holds them equal to rust-toolchain.toml and to the bun pin of
# host/deployments/pc-stage-account/install-tools.sh.
rust=1.100.0
bun=1.4.3
bun_sha256=7ce7d6b654eddeec20afddf2396317fba6dc19ab52788a27e894e1806bf8f24b
rustup_init=1.29.4
rustup_init_sha256=dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13
# The sha256 of Tailscale's signing key, the same file for each Ubuntu release.
tailscale_key_sha256=3e03dacf222698c60b8e2f990b809ca1b3e104de127767864284e6c228f1fb39
# Where install keeps the bytes of each file it replaces.
kept=/var/backups/ap-bootstrap
# The port of the second tailscaled of a WSL machine, which shares the network of the user's own.
wsl_port=41642
wsl_conf="boot.systemd=true automount.enabled=false automount.mountFsTab=false interop.enabled=false interop.appendWindowsPath=false user.default=apcheck"
# The sandbox of crates/ap/src/check/pc.sh: its namespaces around a command that prints its uid.
sandbox="bwrap --unshare-user --uid 0 --gid 0 --unshare-pid --unshare-net --die-with-parent --new-session --ro-bind / / --dev /dev --proc /proc id -u"

differences=
differ() { # <check> <wanted> <found>
  differences="$differences$(printf '{"check":"%s","wanted":"%s","found":"%s"}' "$(quote "$1")" "$(quote "$2")" "$(quote "$3")")
"
}
quote() { printf '%s' "$1" | tr '\000-\037' ' ' | sed 's/\\/\\\\/g; s/"/\\"/g'; }

is_wsl() { grep -qi microsoft "$root/proc/version" 2>/dev/null; }
os_value() { sed -n "s/^$1=\"\{0,1\}\([^\"]*\)\"\{0,1\}$/\1/p" "$root/etc/os-release" 2>/dev/null; }
os_supported() {
  [ "$(os_value ID)" = ubuntu ] || return 1
  v=$(os_value VERSION_ID)
  major=$(printf '%s' "$v" | cut -d. -f1)
  case $major in '' | *[!0-9]*) return 1 ;; esac
  [ "$major" -ge 24 ]
}
# The value of one section.key of wsl.conf, the last one winning.
wsl_value() {
  awk -F= -v want="$1" '
    { gsub(/[ \t\r]/, "") }
    /^\[.*\]$/ { s = substr($0, 2, length($0) - 2); next }
    s "." $1 == want { v = $2 }
    END { print v }' "$root/etc/wsl.conf" 2>/dev/null
}

# A shell command in the account's login environment, as the PC's side of ap check reads it.
as_account() {
  set -- sh -c 'cd /; [ -r "$HOME/.profile" ] && . "$HOME/.profile" >/dev/null 2>&1; RUSTUP_AUTO_INSTALL=0; export RUSTUP_AUTO_INSTALL; eval "$1"' sh "$1"
  if [ "$(id -un)" = "$account" ]; then
    HOME=$home "$@"
  else
    runuser -u "$account" -- env HOME="$home" USER="$account" LOGNAME="$account" "$@"
  fi
}

check_account() {
  home=$(getent passwd "$account" | cut -d: -f6)
  if [ -z "$home" ]; then
    differ account "$account exists" "no such account"
    return 1
  fi
  if [ "$(id -un)" != "$account" ] && [ "$(id -u)" != 0 ]; then
    differ account "verify runs as $account or root" "$(id -un)"
    return 1
  fi
  [ "$home" = "$root$home_wanted" ] || differ account-home "$home_wanted" "$home"
  [ "$(id -u "$account")" != 0 ] || differ account-uid "not root" "0"
  for g in $(id -nG "$account"); do
    case $g in root | sudo | adm | wheel | docker | lxd) differ account-group "not in group $g" "member" ;; esac
  done
  state=$(as_account "passwd -S $account" 2>/dev/null | awk '{print $2}')
  [ "$state" = L ] || differ account-password "locked (L)" "${state:-unread}"
  if as_account 'sudo -n true' >/dev/null 2>&1; then differ account-sudo "no sudo" "sudo runs without a password"; fi
}

check_toolchains() {
  for p in $programs; do
    as_account "command -v $p" >/dev/null 2>&1 || differ program "$p on the PATH" "missing"
  done
  for p in rustup cargo rustc; do
    found=$(as_account "command -v $p" 2>/dev/null)
    [ "$found" = "$home/.cargo/bin/$p" ] || differ rust-path "$home/.cargo/bin/$p" "${found:-missing}"
  done
  found=$(as_account 'rustup default' 2>/dev/null)
  case $found in "$rust"-*) ;; *) differ rust-default "$rust" "${found:-none}" ;; esac
  components=$(as_account "rustup component list --toolchain $rust --installed" 2>/dev/null)
  for c in cargo clippy rustc rustfmt; do
    printf '%s\n' "$components" | grep -q "^$c-" || differ rust-component "$c of $rust" "not installed"
  done
  found=$(sha256sum "$root/usr/local/bin/bun" 2>/dev/null | cut -d' ' -f1)
  [ "$found" = "$bun_sha256" ] || differ bun "bun $bun at /usr/local/bin/bun, sha256 $bun_sha256" "${found:-missing}"
}

check_sandbox() {
  found=$(as_account "$sandbox" 2>&1)
  [ "$found" = 0 ] || differ sandbox "bwrap runs a command as uid 0 in its own namespaces" "$found"
  resolver=$(readlink -f "$root/etc/resolv.conf" 2>/dev/null)
  [ -f "$resolver" ] || differ resolver "/etc/resolv.conf resolves to a regular file" "${resolver:-nothing}"
}

# File names that usually hold a secret, outside the toolchain and the trees the checks unpack.
check_credentials() {
  list=$(as_account 'find "$HOME" -maxdepth 5 \( -path "$HOME/work" -o -path "$HOME/.rustup" -o -path "$HOME/.cargo/registry" \) -prune -o ! -type d \( -name .netrc -o -name .git-credentials -o -name .npmrc -o -name .env -o -name "credentials*" -o -name .credentials.json -o -name application_default_credentials.json -o -name auth.json -o -name hosts.yml -o -name id_rsa -o -name id_dsa -o -name id_ecdsa -o -name id_ed25519 -o -name "*.pem" -o -name "*.key" -o -name "*.p12" -o -name "*token*" \) -print' 2>/dev/null | LC_ALL=C sort)
  [ -n "$list" ] || return 0
  while IFS= read -r f; do
    differ credential "no credential-like file in the account's home" "~${f#"$home"}"
  done <<EOF
$list
EOF
}

check_tailscale() {
  found=$(tailscale status --json --peers=false 2>/dev/null | python3 -I -c 'import json, sys
d = json.load(sys.stdin)
print(d.get("BackendState"), ",".join((d.get("Self") or {}).get("Tags") or []))' 2>/dev/null)
  case $found in "Running "*) ;; *) differ tailscale "signed in and running" "${found:-no status}" ;; esac
  case ",${found#* }," in *",$tag,"*) ;; *) differ tailscale-tag "$tag" "${found#* }" ;; esac
  tailscale debug prefs 2>/dev/null | grep -q '"RunSSH": *true' || differ tailscale-ssh "Tailscale SSH on" "off or unread"
}

check_wsl() {
  for pair in $wsl_conf; do
    found=$(wsl_value "${pair%=*}")
    [ "$found" = "${pair#*=}" ] || differ wsl.conf "$pair" "${found:-unset}"
  done
  n=$(grep -c drvfs "$root/proc/mounts" 2>/dev/null)
  [ "${n:-0}" = 0 ] || differ wsl-mounts "no Windows drive mounted" "$n drvfs mounts"
  args=$(ps -o args= -C tailscaled 2>/dev/null | grep -- '--state=')
  case $args in *--tun=userspace-networking*) ;; *) differ tailscaled "--tun=userspace-networking" "${args:-not running}" ;; esac
  case $args in *--socks5-server* | *--outbound-http-proxy-listen*) differ tailscaled "no proxy flag" "$args" ;; esac
}

verify() {
  differences=
  os_supported || differ os "Ubuntu 24.04 or later" "$(os_value ID) $(os_value VERSION_ID)"
  for p in $packages; do
    found=$(dpkg-query -W -f='${db:Status-Status}' "$p" 2>/dev/null)
    [ "$found" = installed ] || differ package "$p installed" "${found:-not installed}"
  done
  engine=
  if check_account; then
    check_toolchains
    check_sandbox
    check_credentials
    engine=$(as_account 'ont --version' 2>/dev/null)
  fi
  check_tailscale
  if is_wsl; then check_wsl; fi

  if [ -z "$differences" ]; then
    printf '{"result":"ok","engine":"%s","differences":[]}\n' "$(quote "$engine")"
    return 0
  fi
  printf '{"result":"differs","engine":"%s","differences":[\n' "$(quote "$engine")"
  printf '%s' "$differences" | sed '$!s/$/,/'
  printf ']}\n'
  return 1
}

stop() { printf 'bootstrap-worker: %s\n' "$1" >&2; exit "${2:-2}"; }

# install changes system files and services, so it takes a new machine or one that it has built. It
# refuses a machine in somebody's use before it changes anything.
refuse_used_machine() {
  if command -v tailscale >/dev/null 2>&1; then
    found=$(tailscale status --json --peers=false 2>/dev/null | python3 -I -c 'import json, sys
d = json.load(sys.stdin)
print(d.get("BackendState"), ",".join((d.get("Self") or {}).get("Tags") or []))' 2>/dev/null)
    case $found in
      "NeedsLogin "* | "NoState "*) ;;
      *) case ",${found#* }," in
        *",$tag,"*) ;;
        *) stop "this machine is signed in to a tailnet without $tag, or its tailscale cannot be read: nothing was changed" ;;
      esac ;;
    esac
  fi
  if is_wsl; then
    found=$(wsl_value user.default)
    case $found in '' | "$account") ;; *) stop "/etc/wsl.conf names the default user $found: nothing was changed" ;; esac
  fi
  # An account of a person that holds keys, tool settings or toolchains is a setup in use.
  getent passwd | while IFS=: read -r name _ uid _ _ dir _; do
    [ "$uid" -ge 1000 ] && [ "$uid" -lt 65534 ] && [ "$name" != "$account" ] || continue
    for f in .gitconfig .git-credentials .netrc .npmrc .config/gh .ssh/id_rsa .ssh/id_ecdsa .ssh/id_ed25519 .claude .codex .gemini .cargo .rustup .bun .nvm .vscode-server; do
      [ ! -e "$dir/$f" ] || stop "the account $name has its own setup (~/$f): nothing was changed"
    done
  done || exit
}

# Keeps the bytes of a file that install is about to replace. The name carries their sha256, so a
# later run adds a copy and overwrites none.
keep() {
  [ -f "$1" ] || return 0
  copy=$kept$1.$(sha256sum "$1" | cut -c1-64)
  [ ! -e "$copy" ] || return 0
  mkdir -p "${copy%/*}" && cp -p "$1" "$copy"
}

install_tailscale() {
  command -v tailscale >/dev/null 2>&1 && return 0
  codename=$(os_value VERSION_CODENAME)
  key=/usr/share/keyrings/tailscale-archive-keyring.gpg
  list=/etc/apt/sources.list.d/tailscale.list
  curl -fsSL -o "$scratch/tailscale.gpg" "https://pkgs.tailscale.com/stable/ubuntu/$codename.noarmor.gpg"
  [ "$(sha256sum "$scratch/tailscale.gpg" | cut -d' ' -f1)" = "$tailscale_key_sha256" ] || stop "tailscale: the signing key does not have the pinned sha256" 1
  keep "$key"
  keep "$list"
  install -m 644 "$scratch/tailscale.gpg" "$key"
  printf 'deb [signed-by=%s] https://pkgs.tailscale.com/stable/ubuntu %s main\n' "$key" "$codename" >"$list"
  apt-get update
}

install_bun() {
  [ "$(sha256sum /usr/local/bin/bun 2>/dev/null | cut -d' ' -f1)" != "$bun_sha256" ] || return 0
  curl -fsSL -o "$scratch/bun.zip" "https://github.com/oven-sh/bun/releases/download/bun-v$bun/bun-linux-x64.zip"
  unzip -q -o "$scratch/bun.zip" -d "$scratch"
  [ "$(sha256sum "$scratch/bun-linux-x64/bun" | cut -d' ' -f1)" = "$bun_sha256" ] || stop "bun: the download does not have the pinned sha256" 1
  keep /usr/local/bin/bun
  install -m 755 -o root -g root "$scratch/bun-linux-x64/bun" /usr/local/bin/bun
}

install_rust() {
  if ! as_account 'test -x "$HOME/.cargo/bin/rustup"'; then
    curl -fsSL -o "$scratch/rustup-init" "https://static.rust-lang.org/rustup/archive/$rustup_init/x86_64-unknown-linux-gnu/rustup-init"
    [ "$(sha256sum "$scratch/rustup-init" | cut -d' ' -f1)" = "$rustup_init_sha256" ] || stop "rustup-init: the download does not have the pinned sha256" 1
    chmod 755 "$scratch" "$scratch/rustup-init"
    as_account "$scratch/rustup-init -y --profile minimal --default-toolchain none"
  fi
  as_account "\"\$HOME/.cargo/bin/rustup\" toolchain install $rust --profile minimal -c clippy -c rustfmt && \"\$HOME/.cargo/bin/rustup\" default $rust"
  as_account 'command -v cargo >/dev/null' || as_account 'echo ". \"\$HOME/.cargo/env\"" >>"$HOME/.profile"'
}

install_wsl() {
  for pair in $wsl_conf; do
    [ "$(wsl_value "${pair%=*}")" = "${pair#*=}" ] && continue
    keep /etc/wsl.conf
    printf '[boot]\nsystemd=true\n\n[automount]\nenabled=false\nmountFsTab=false\n\n[interop]\nenabled=false\nappendWindowsPath=false\n\n[user]\ndefault=apcheck\n' >/etc/wsl.conf
    restart_wsl=1
    break
  done
  [ -d /run/systemd/system ] || stop "systemd is not running: run 'wsl --terminate <distribution>' in Windows, then install again" 3
}

# The settings file of tailscaled with the port and the mode of a second daemon, also where the file
# had neither line or had them commented out.
tailscaled_settings() {
  # sed, not grep: a file with no other line, or none at all, is no failure.
  [ ! -f "$1" ] || sed -E '/^[# ]*(PORT|FLAGS)=/d' "$1"
  printf 'PORT=%s\nFLAGS=--tun=userspace-networking\n' "$wsl_port"
}

install_tailscaled() {
  if is_wsl; then
    tailscaled_settings /etc/default/tailscaled >"$scratch/tailscaled"
    systemctl enable tailscaled
    if cmp -s "$scratch/tailscaled" /etc/default/tailscaled; then
      systemctl start tailscaled
    else
      keep /etc/default/tailscaled
      cat "$scratch/tailscaled" >/etc/default/tailscaled
      systemctl restart tailscaled
    fi
  else
    systemctl enable --now tailscaled
  fi
}

# Ubuntu may refuse user namespaces to a program without an AppArmor profile; give bwrap one then.
install_sandbox() {
  [ "$(as_account "$sandbox" 2>/dev/null)" != 0 ] || return 0
  [ -d /etc/apparmor.d ] || return 0
  keep /etc/apparmor.d/ap-bwrap
  printf 'abi <abi/4.0>,\ninclude <tunables/global>\nprofile ap-bwrap /usr/bin/bwrap flags=(unconfined) {\n  userns,\n}\n' >/etc/apparmor.d/ap-bwrap
  apparmor_parser -r /etc/apparmor.d/ap-bwrap
}

join_tailnet() {
  if tailscale status --json --peers=false 2>/dev/null | python3 -I -c 'import json, sys
d = json.load(sys.stdin)
sys.exit(not (d.get("BackendState") == "Running" and sys.argv[1] in ((d.get("Self") or {}).get("Tags") or [])))' "$tag"; then
    tailscale set --ssh
  else
    # Prints the sign-in link and waits for the owner. No auth key is made.
    tailscale up --hostname="${WORKER_NAME:-ap-checks}" --ssh --advertise-tags="$tag"
  fi
}

install_all() {
  [ "$(id -u)" = 0 ] || stop "install runs as root"
  root=
  os_supported || stop "install needs Ubuntu 24.04 or later"
  [ "$(uname -m)" = x86_64 ] || stop "install needs x86_64"
  refuse_used_machine
  set -e
  export DEBIAN_FRONTEND=noninteractive
  restart_wsl=0
  getent passwd "$account" >/dev/null || useradd -m -s /bin/bash "$account"
  if is_wsl; then install_wsl; fi
  scratch=$(mktemp -d)
  trap 'rm -rf -- "$scratch"' EXIT
  apt-get update
  apt-get install -y curl ca-certificates
  install_tailscale
  # shellcheck disable=SC2086
  apt-get install -y $packages
  passwd -l "$account" >/dev/null
  for g in root sudo adm wheel docker lxd; do
    case " $(id -nG "$account") " in *" $g "*) gpasswd -d "$account" "$g" ;; esac
  done
  home=$(getent passwd "$account" | cut -d: -f6)
  install_bun
  install_rust
  install_sandbox
  install_tailscaled
  join_tailnet
  set +e
  [ "$restart_wsl" = 0 ] || printf 'bootstrap-worker: wsl.conf changed: run "wsl --terminate <distribution>" in Windows, start it and run verify\n' >&2
  verify
}

main() {
  root=${AP_ROOT:-}
  case "${1:-verify}" in
    verify) verify ;;
    install) install_all ;;
    *) stop "usage: bootstrap-worker.sh [verify|install]" ;;
  esac
}
# Nothing reads standard input, which may be this script itself.
main "$@" </dev/null
