# The PC's side of a stage of `ap run` (specs/ap/run.md R59 to R61, R79, R80, R84), run as `bash -c` through `tailscale ssh`
# with one payload on standard input: the section `tar <bytes>` (the worktree's state as specs/ap/check.md R7
# sends it), the section `extra <bytes>` (a tar of the commit of origin/main, each read-only file and the
# proxy's text), then, to the end, the bytes the CLI reads on its standard input. Arguments: <work> <key>
# <nonce> <seconds> <cwd> <scratch> <session> <the six words of the proxy's `outside` form, the socket
# being the placeholder /ap-egress.sock> <n> <n words NAME=value> <the CLI's words: claude, agy or codex first>. The look runs in a
# sandbox that is an allow-list; the proxy's lines go to <work>/egress/<nonce>.lines and nowhere else.
work=$1 key=$2 nonce=$3 limit=$4 cwd=$5 scratch=$6 session=$7
shift 7
start=$(date +%s)
boot_id=
read -r boot_id 2>/dev/null < /proc/sys/kernel/random/boot_id || boot_id=
case $boot_id in '' | *[!0-9a-fA-F-]*) boot_id= ;; esac
# The stage account's own login environment (the toolchain's PATH), quietly.
if [ -r "$HOME/.profile" ]; then . "$HOME/.profile" >/dev/null 2>&1 </dev/null; fi
# Every process of this script keeps to the first processors of the PC, so that all checks and stages together
# leave the rest to Windows, which the user works in (specs/ap/check.md R48): 14 of 22, never fewer than one.
grep -qi microsoft /proc/sys/kernel/osrelease 2>/dev/null && command -v taskset >/dev/null 2>&1 && {
  cpu_all=$(getconf _NPROCESSORS_ONLN 2>/dev/null) || cpu_all=
  case $cpu_all in '' | *[!0-9]*) ;; *)
    [ "$cpu_all" -le 2 ] || taskset -cp "0-$((cpu_all * 14 / 22 - 1))" "$$" >/dev/null 2>&1 ;;
  esac
}
set -u
say() { printf 'stage: pc: %s\n' "$1" >&2; }
bad() { say "$1"; exit 3; }
case $key in ????????????????) ;; *) bad "bad key" ;; esac
case $key in *[!0-9a-f]*) bad "bad key" ;; esac
case $nonce in '' | *[!0-9a-f-]*) bad "bad nonce" ;; esac
case $limit in '' | *[!0-9]*) bad "bad limit" ;; esac
case $work in /*) ;; *) bad "bad work" ;; esac
case $cwd in /*) ;; *) bad "bad cwd" ;; esac
case $scratch in /*) ;; *) bad "bad scratch" ;; esac
case $session in ????????-????-????-????-????????????) ;; *) bad "bad session" ;; esac
case $session in *[!0-9a-f-]*) bad "bad session" ;; esac
[ "$#" -ge 7 ] || bad "arguments"
[ "$1" = outside ] && [ "$2" = /ap-egress.sock ] && [ "$3" = "$nonce" ] || bad "proxy words"
role=$4 names=$5 ranges=$6 ne=$7
shift 7
case $ne in '' | *[!0-9]*) bad "bad count" ;; esac
[ "$#" -ge "$ne" ] || bad "arguments"
envw=("${@:1:$ne}")
shift "$ne"
for w in ${envw[@]+"${envw[@]}"}; do
  case ${w%%=*} in '' | [0-9]* | *[!A-Za-z0-9_]*) bad "bad variable" ;; esac
  case $w in *=*) ;; *) bad "bad variable" ;; esac
done
cli=("$@")
kind=${cli[0]-}
case $kind in claude | agy | codex) ;; *) bad "not the CLI" ;; esac
# An `agy` stage's prompt is one argument of its CLI (specs/ap/run.md R79): the payload's CLI input, put
# in place of the placeholder that follows `--print`.
if [ "$kind" = agy ]; then
  for ((i = 1; i + 1 < ${#cli[@]}; i++)); do
    if [ "${cli[i]}" = --print ] && [ "${cli[i+1]}" = /ap-prompt ]; then agy_at=$((i + 1)); break; fi
  done
  [ -n "${agy_at-}" ] || bad "not the CLI"
fi
account_home=$HOME
tree=$work/trees/$key repo=$work/repos/$key home=$work/homes/$session
tmp=$work/tmp/$nonce in=$work/tmp/$nonce/in lines=$work/egress/$nonce.lines
run= outside_pid= build_gate_pid= signin_pid= renew= cli_wait_pid= locked=0 patched=0 tree_placed=0
# What the launch leaves for a caller whose link broke (specs/ap/run.md R95): the CLI's stream, its standard
# error and, last, its exit, each of mode 0600 and named by the nonce.
stream=$work/egress/$nonce.stream cli_err=$work/egress/$nonce.cli.err ended=$work/egress/$nonce.exit
copy_pid= record_pids=() signalled=0 streaming=0
# A write into a link that broke fails and ends nothing here; no child inherits a caught signal.
trap : PIPE
# Removes paths; a link is removed, never followed (find does not follow one, even as an argument).
clean() { find "$@" -type d ! -perm -u=rwx -exec chmod u+rwx {} + 2>/dev/null; rm -rf -- "$@"; }
# Makes an author's patch at most once, bounded in time, while the key lock is still held (R88 (a)).
save_patch() {
  [ "$locked" -eq 1 ] && [ "$patched" -eq 0 ] && [ "$tree_placed" -eq 1 ] || return 0
  [ "$role" = implementer ] || [ "$role" = fixer ] || return 0
  patched=1
  [ ! -e "$work/egress/$nonce.patch" ] || return 0
  timeout -k 5 30 bash -c '. "$1" && make_patch "$2" "$3" "$4" "$5" "$6"' \
    ap-make-patch "$in/extra/patch.sh" "$repo" "$tree" "$head" "$tmp/patch" "$work/egress/$nonce.patch" 9>&- ||
    say "patch"
}
# At the end: the CLI (if still running after a signal) stops, an author's patch is made before the
# key lock is released, the keeping of the derived sign-in ends, the build gate and proxy outside parts
# end (removing their sockets), the role file beside the key lock goes, then the call's directories
# go, the derived sign-in with them; the lines file stays for the fetch of the caller, which removes it.
pid_alive() {
  local s rest
  { IFS= read -r s < "/proc/$1/stat"; } 2>/dev/null || return 1
  rest=${s##*) }
  [ "${rest%% *}" != Z ]
}
finish() {
  local rc=$? size=0
  # A hang-up or a stop during the cleanup does not cut it short.
  trap '' HUP TERM INT
  if [ -n "$cli_wait_pid" ]; then
    if [ -f "$tmp/cli" ] && [ ! -L "$tmp/cli" ] && read -r cli_pid cli_began < "$tmp/cli"; then
      case $cli_pid:$cli_began in :* | *: | *[!0-9:]*) ;; *)
        cli_running() {
          local s rest
          { IFS= read -r s < "/proc/$cli_pid/stat"; } 2>/dev/null || return 1
          rest=${s##*) }
          local -a st
          IFS=' ' read -r -a st <<< "$rest"
          [ "${st[0]-}" != Z ] && [ "${st[19]-}" = "$cli_began" ]
        }
        if cli_running && kill -TERM "$cli_pid" 2>/dev/null; then
          for _ in $(seq 1 50); do cli_running || break; sleep 0.1; done
          cli_running && kill -KILL "$cli_pid" 2>/dev/null
        fi ;;
      esac
    elif pid_alive "$cli_wait_pid"; then
      kill -TERM "$cli_wait_pid" 2>/dev/null
      for _ in $(seq 1 20); do pid_alive "$cli_wait_pid" || break; sleep 0.1; done
      pid_alive "$cli_wait_pid" && kill -KILL "$cli_wait_pid" 2>/dev/null
    fi
    wait "$cli_wait_pid" 2>/dev/null
  fi
  for p in $copy_pid ${record_pids[@]+"${record_pids[@]}"}; do
    kill -KILL "$p" 2>/dev/null
    wait "$p" 2>/dev/null
  done
  save_patch
  if [ -n "$signin_pid" ]; then
    kill -TERM "$signin_pid" 2>/dev/null
    wait "$signin_pid" 2>/dev/null
  fi
  if [ -n "$build_gate_pid" ]; then
    kill -TERM "$build_gate_pid" 2>/dev/null
    for _ in $(seq 1 50); do kill -0 "$build_gate_pid" 2>/dev/null || break; sleep 0.1; done
    kill -KILL "$build_gate_pid" 2>/dev/null
    wait "$build_gate_pid" 2>/dev/null
  fi
  if [ -n "$outside_pid" ]; then
    kill -TERM "$outside_pid" 2>/dev/null
    for _ in $(seq 1 150); do kill -0 "$outside_pid" 2>/dev/null || break; sleep 0.1; done
    kill -KILL "$outside_pid" 2>/dev/null
    wait "$outside_pid" 2>/dev/null
  fi
  if [ "$locked" -eq 1 ]; then rm -f -- "$work/locks/$key.role"; fi
  if [ -n "$run" ]; then clean "$run"; fi
  if [ -n "$renew" ]; then clean "$renew"; fi
  clean "$tmp"
  # Last of all, for a caller whose link still stands, that this side ended by itself (R95): not after a
  # signal, which is how a PC that shuts down ends it. A link that takes nothing holds this side 2 seconds.
  if [ "$signalled" -eq 0 ]; then
    if [ "$streaming" -eq 1 ]; then size=$(wc -c < "$stream" 2>/dev/null) || size=0; fi
    say "ended $nonce $rc ${size//[!0-9]/}" 9>&- &
    p=$!
    for _ in $(seq 1 20); do pid_alive "$p" || break; sleep 0.1; done
    kill -KILL "$p" 2>/dev/null
    wait "$p" 2>/dev/null
  fi
}
trap finish EXIT
trap 'signalled=1; exit 129' HUP
trap 'signalled=1; exit 143' TERM
trap 'signalled=1; exit 130' INT
mkdir -p -- "$work/trees" "$work/repos" "$work/locks" "$work/used" "$work/homes" "$work/tmp" || bad "work directory"
mkdir -p -m 0700 -- "$work/egress" && chmod 0700 -- "$work/egress" || bad "work directory"
mkdir -- "$tmp" "$in" "$in/extra" || bad "work directory"
# This process, so that a question (ask.sh) can tell whether the launch lives (R95): its number, its start
# time (the 22nd field of its `stat`) and the boot it runs in.
read -r -a st < "/proc/$$/stat" && printf '%s %s %s\n' "$$" "${st[21]}" "${boot_id:--}" > "$tmp/side" || bad "work directory"

# The payload: two framed tars, then the CLI's input.
len=
section() {
  local name n
  IFS=' ' read -r name n || return 1
  [ "$name" = "$1" ] || return 1
  case $n in '' | *[!0-9]*) return 1 ;; esac
  len=$n
}
section tar && head -c "$len" | tar -x -C "$in" -f - || bad "payload"
section extra && head -c "$len" | tar -x -C "$in/extra" -f - || bad "payload"
cat > "$in/stdin" || bad "payload"
# `make_patch` (specs/ap/run.md R84, R88), read whole before the CLI.
. "$in/extra/patch.sh" || bad "payload"

# One look per worktree at a time: the lock of the key, held to the end. The wait counts against the
# time limit.
exec 9>"$work/locks/$key" || bad "lock"
wait=$((start + limit - $(date +%s)))
[ "$wait" -ge 0 ] || wait=0
flock -w "$wait" 9 || bad "lock"
locked=1
rm -f -- "$work/locks/$key.role" && printf '%s %s\n' "$$" "$role" > "$work/locks/$key.role" || bad "lock"
say "locked $nonce"
touch -- "$work/used/$key"

# A tree no call has used for seven days goes, under its key's lock (check.md R12), except a key
# whose <key>.tree exists, which waits 30 days (run.md R88).
stale() {
  local k=$1 age=$2
  if [ -e "$work/used/$k" ]; then set -- "$work/used/$k"; else set -- "$work/trees/$k" "$work/repos/$k" "$work/bun-cache/$k"; fi
  for p; do [ ! -e "$p" ] || [ -n "$(find "$p" -maxdepth 0 -mtime "+$age")" ] || return 1; done
}
for d in "$work"/trees/* "$work"/repos/* "$work"/bun-cache/*; do
  k=${d##*/}
  case $k in "$key" | *[!0-9a-f]*) continue ;; ????????????????) ;; *) continue ;; esac
  [ -e "$d" ] || continue
  (
    flock -n 8 || exit 0
    if [ -e "$work/locks/$k.tree" ] || [ -L "$work/locks/$k.tree" ]; then
      stale "$k" 29 && { [ ! -e "$work/locks/$k.tree" ] || [ -n "$(find "$work/locks/$k.tree" -maxdepth 0 -mtime +29)" ]; } || exit 0
    else
      stale "$k" 6 || exit 0
    fi
    clean "$work/trees/$k" "$work/repos/$k" "$work/bun-cache/$k" "$work/used/$k" "$work/locks/$k.role" "$work/locks/$k.tree"
  ) 8>"$work/locks/$k" 9>&-
done
# What a call left without its cleanup, a day later: a temporary directory, a home, a lines file no
# fetch removed. Owed patches, their marks, and kept trees and their patches wait 30 days (run.md R88).
for d in tmp homes; do
  find "$work/$d" -mindepth 1 -maxdepth 1 -mmin +1440 -print0 | while IFS= read -r -d '' old; do
    case $old in "$tmp" | "$home") continue ;; esac
    clean "$old"
  done
done
find "$work/egress" -mindepth 1 -maxdepth 1 -mmin +1440 -print0 | while IFS= read -r -d '' old; do
  case ${old##*/} in
    *.patch | *.patch.restarted | *.slow)
      [ -n "$(find "$old" -maxdepth 0 -mtime +29)" ] || continue ;;
  esac
  clean "$old"
done
if [ -d "$work/kept" ] && [ ! -L "$work/kept" ]; then
  find "$work/kept" -mindepth 1 -maxdepth 1 -mtime +29 -print0 | while IFS= read -r -d '' old; do
    clean "$old"
  done
fi

# The repository and the tree as `ap check` keeps them (check.md R6), and the ref origin/main. The file
# <key>.tree names the launch whose tree stands, for the fetch of its patch (run.md R88): the earlier one's
# goes before its tree does, an author's own is written once its tree is placed.
rm -f -- "$work/locks/$key.tree" || bad "lock"
g() { git --git-dir="$repo" --work-tree="$tree" -c core.hooksPath=/dev/null -c gc.auto=0 -c maintenance.auto=false "$@"; }
if [ -L "$repo" ] || [ ! -d "$repo" ] || [ ! -f "$repo/HEAD" ] || [ -L "$repo/HEAD" ]; then
  clean "$repo"
  git -c init.defaultBranch=main -c core.hooksPath=/dev/null init -q --bare -- "$repo" || bad "git init"
fi
clean "$repo/hooks" "$repo/info" "$repo/commondir" "$repo/gitdir" "$repo/objects/info/alternates" "$repo/objects/info/http-alternates" "$repo/index"
mkdir -p -- "$repo/info" && cp -- "$in/exclude" "$repo/info/exclude" && cp -- "$in/global-excludes" "$repo/ap-check-excludes" &&
  printf '[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\texcludesFile = %s\n' "$repo/ap-check-excludes" > "$repo/config" ||
  bad "repository"
head=$(cat -- "$in/head")
if [ -f "$in/head.bundle" ]; then
  g fetch -q --no-tags "$in/head.bundle" "+HEAD:refs/ap-check/head" || bad "bundle"
fi
g update-ref --no-deref HEAD "$head" && [ "$(g rev-parse -q --verify HEAD)" = "$head" ] || bad "head"
if [ -f "$in/extra/main" ]; then
  main=$(cat -- "$in/extra/main")
  case $main in '' | *[!0-9a-f]*) bad "main" ;; esac
  if [ -f "$in/extra/main.bundle" ]; then
    g fetch -q --no-tags "$in/extra/main.bundle" "+refs/remotes/origin/main:refs/ap-check/main" || bad "main"
  fi
  g update-ref refs/remotes/origin/main "$main" && [ "$(g rev-parse -q --verify "refs/remotes/origin/main^{commit}")" = "$main" ] || bad "main"
else
  g update-ref -d refs/remotes/origin/main 2>/dev/null
fi
mkdir -p -- "$tree" && find "$tree" -mindepth 1 -maxdepth 1 -print0 | while IFS= read -r -d '' old; do clean "$old"; done
tar -x -p -C "$tree" -f "$in/tree.tar" || bad "files"
[ ! -e "$tree/.git" ] && [ ! -L "$tree/.git" ] && mkdir -- "$tree/.git" || bad "files"
g update-index -z --index-info < "$in/index-info" || bad "index"
g update-index -q --refresh >/dev/null 2>&1
if [ "$role" = implementer ] || [ "$role" = fixer ]; then
  printf '%s %s %s\n' "$nonce" "$head" "$boot_id" > "$work/locks/$key.tree" || bad "lock"
  tree_placed=1
fi

# The look's home, where the CLI keeps its session (so an ask resumes in it), and what it may read of
# the account's Claude configuration directory: its CLAUDE.md, and a sign-in derived from the account's
# (below). A name the binds cover is absent or a regular file, never a link: no look loads what another
# wrote. An `agy` or `codex` stage's home holds the sign-in of its own runtime alone (R79, R80): no file
# of the account's configuration is copied or bound.
[ ! -L "$home" ] || bad "home"
[ -d "$home" ] || mkdir -m 0700 -- "$home" || bad "home"
cfg=${CLAUDE_CONFIG_DIR:-$HOME/.claude}
credentials=()
case $kind in
  claude) covered=(.credentials.json CLAUDE.md) ;;
  codex) covered=(auth.json) ;;
  agy) covered=(.gemini/antigravity-cli/antigravity-oauth-token) ;;
esac
if [ "$kind" = agy ]; then
  for d in .gemini .gemini/antigravity-cli; do
    if [ -e "$home/$d" ] || [ -L "$home/$d" ]; then
      [ -d "$home/$d" ] && [ ! -L "$home/$d" ] || bad "home"
    else
      mkdir -m 0700 -- "$home/$d" || bad "home"
    fi
  done
fi
for f in "${covered[@]}"; do
  if [ -e "$home/$f" ] || [ -L "$home/$f" ]; then
    [ -f "$home/$f" ] && [ ! -L "$home/$f" ] || bad "home"
  fi
done
if [ "$kind" = claude ] && [ -f "$cfg/CLAUDE.md" ] && [ ! -L "$cfg/CLAUDE.md" ]; then credentials+=(--ro-bind "$cfg/CLAUDE.md" "$home/CLAUDE.md"); fi

# What only this call knows, under a random name that is not the nonce: the look's scratch directory,
# the directory of the proxy's socket, the directory of its `ap`, and copies of its read-only files.
id=$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n')
case $id in ????????????????????????????????) ;; *) bad "random" ;; esac
run=$work/tmp/$id
mkdir -m 0700 -- "$run" "$run/sock" "$run/bin" "$run/ro" "$run/scratch" "$run/scratch/tmp" "$run/scratch/target" || bad "work directory"
readonly_binds=()
i=0
if [ -f "$in/extra/ro-paths" ]; then
  while IFS= read -r -d '' p; do
    case $p in /*) ;; *) bad "read-only path" ;; esac
    [ -f "$in/extra/ro/$i" ] || bad "read-only file"
    cp -- "$in/extra/ro/$i" "$run/ro/$i" && chmod 0444 -- "$run/ro/$i" || bad "read-only file"
    readonly_binds+=(--ro-bind "$run/ro/$i" "$p")
    i=$((i + 1))
  done < "$in/extra/ro-paths"
fi

found() {
  local p
  p=$(command -v "$1" 2>/dev/null) || return 1
  case $p in /*) [ -f "$p" ] && printf '%s' "$p" ;; *) return 1 ;; esac
}
python=$(found python3) || bad "python3"

# The look's `ap` (R61): the build of `ap check` in the look's own view, and nothing else of `ap`.
{
  printf '#!/bin/bash\ncwd=%q\ndeadline=%s\npython=%q\nbuild_sock=/ap-egress/ap-build.sock\n' "$cwd" "$((start + limit))" "$python"
  cat <<'EOF'
fail() {
  printf '%s\n' '{"error":{"code":"not_on_pc","field":"args","detail":"no door on the PC: ap fn and every other verb are not served here; read the worktree instead"}}' >&2
  exit 2
}
[ "${1-}" = check ] && { [ "${2-}" = "$cwd" ] || { [ "${2-}" = . ] && [ "$(pwd -P)" = "$cwd" ]; }; } || fail
shift 2
timeout=2580
if [ "${1-}" = --timeout ]; then
  case ${2-} in '' | *[!0-9]* | 0*) fail ;; esac
  [ "$2" -le 14400 ] || fail
  timeout=$2
  shift 2
fi
cmd=(./check)
if [ "$#" -gt 0 ]; then
  [ "$1" = -- ] && [ "$#" -ge 2 ] && [ -n "$2" ] || fail
  shift
  cmd=("$@")
fi
# Refuse a whole-suite command in a stage view (specs/ap/check.md R40, specs/ap/door.md R15).
env_name() {
  case $1 in
    '' | [0-9]* | *[!ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_]*) return 1 ;;
    *) return 0 ;;
  esac
}
ap_check_whole() {
  [ "$#" -ge 2 ] && [ "$1" = check ] || return 1
  shift
  if [ "$1" = --cloud-only ]; then
    shift
    [ "$#" -ge 1 ] || return 1
  fi
  case $1 in -*) return 1 ;; esac
  shift
  while [ "$#" -gt 0 ]; do
    case $1 in
      --here | --no-wait | --cloud-only) shift ;;
      --timeout | --reason)
        [ "$#" -ge 2 ] || return 1
        shift 2
        ;;
      *) return 1 ;;
    esac
  done
  return 0
}
cargo_test_whole() {
  while [ "$#" -gt 0 ]; do
    case $1 in
      +* | --locked | --offline | --frozen | -q | --quiet | -v | --verbose) shift ;;
      *) break ;;
    esac
  done
  [ "$#" -gt 0 ] || return 1
  case $1 in
    test | t) shift ;;
    *) return 1 ;;
  esac
  local workspace=0 target=0 name=0 package=0 scoped_pkg=0 harness=0 w bare
  while [ "$#" -gt 0 ]; do
    w=$1
    shift
    if [ "$harness" -eq 1 ]; then
      case $w in
        --test-threads | --skip | --format | --color | --logfile | --report-time | --shuffle-seed)
          [ "$#" -gt 0 ] && shift
          ;;
        -*) ;;
        *) name=1; scoped_pkg=1 ;;
      esac
      continue
    fi
    bare=${w%%=*}
    case $bare in
      --) harness=1 ;;
      --workspace | --all) workspace=1 ;;
      -p | --package)
        package=1
        [ "$w" = "$bare" ] && [ "$#" -gt 0 ] && shift
        ;;
      --test | --bin)
        target=1
        scoped_pkg=1
        [ "$w" = "$bare" ] && [ "$#" -gt 0 ] && shift
        ;;
      --example | --bench)
        target=1
        [ "$w" = "$bare" ] && [ "$#" -gt 0 ] && shift
        ;;
      --lib)
        target=1
        scoped_pkg=1
        ;;
      --bins | --doc | --tests)
        target=1
        ;;
      --features | -F | --jobs | -j | --profile | --target | --manifest-path | --target-dir | --exclude | --color | --message-format | --config | -Z | --lockfile-path | --artifact-dir | --build-dir)
        [ "$w" = "$bare" ] && [ "$#" -gt 0 ] && shift
        ;;
      -*) ;;
      *) name=1; scoped_pkg=1 ;;
    esac
  done
  if [ "$package" -eq 1 ]; then
    [ "$workspace" -eq 1 ] || [ "$scoped_pkg" -eq 0 ]
  else
    [ "$workspace" -eq 1 ] || { [ "$target" -eq 0 ] && [ "$name" -eq 0 ]; }
  fi
}
script_check() {
  local depth=$1 s=$2 len=${#2} i=0 quote="" word="" open=0 target=0 c n
  local -a words=()
  while [ "$i" -lt "$len" ]; do
    c=${s:i:1}
    i=$((i + 1))
    if [ -n "$quote" ]; then
      if [ "$c" = "$quote" ]; then
        quote=""
      elif [ "$quote" = '"' ] && [ "$c" = '\' ]; then
        if [ "$i" -lt "$len" ]; then
          word+=${s:i:1}
          i=$((i + 1))
        fi
      else
        word+=$c
      fi
      continue
    fi
    case $c in
      "'" | '"')
        quote=$c
        open=1
        ;;
      '\')
        if [ "$i" -lt "$len" ]; then
          word+=${s:i:1}
          i=$((i + 1))
        fi
        ;;
      '#')
        if [ -z "$word" ] && [ "$open" -eq 0 ]; then
          while [ "$i" -lt "$len" ]; do
            n=${s:i:1}
            i=$((i + 1))
            [ "$n" = $'\n' ] && break
          done
          target=0
          if [ "${#words[@]}" -gt 0 ]; then
            whole_suite_in "$depth" "${words[@]}" && return 0
            words=()
          fi
        else
          word+=$c
        fi
        ;;
      ' ' | $'\t')
        if [ "$open" -eq 1 ] || [ -n "$word" ]; then
          if [ "$target" -eq 1 ]; then
            target=0
          else
            words+=("$word")
          fi
          word=""
          open=0
        fi
        ;;
      '>' | '<' | '&')
        n=""
        [ "$i" -lt "$len" ] && n=${s:i:1}
        if [ "$c" != '&' ] || [ "$n" = '>' ]; then
          if [ "$open" -eq 0 ] && [ -n "$word" ]; then
            case $word in
              *[!0-9]*)
                if [ "$target" -eq 1 ]; then
                  target=0
                else
                  words+=("$word")
                fi
                ;;
            esac
            word=""
          elif [ "$open" -eq 1 ]; then
            if [ "$target" -eq 1 ]; then
              target=0
            else
              words+=("$word")
            fi
            word=""
            open=0
          fi
          while [ "$i" -lt "$len" ]; do
            n=${s:i:1}
            case $n in
              '>' | '<' | '&' | '|') i=$((i + 1)) ;;
              *) break ;;
            esac
          done
          target=1
        else
          if [ "$open" -eq 1 ] || [ -n "$word" ]; then
            if [ "$target" -eq 1 ]; then
              target=0
            else
              words+=("$word")
            fi
            word=""
            open=0
          fi
          target=0
          if [ "${#words[@]}" -gt 0 ]; then
            whole_suite_in "$depth" "${words[@]}" && return 0
            words=()
          fi
        fi
        ;;
      $'\n' | ';' | '|' | '(' | ')')
        if [ "$open" -eq 1 ] || [ -n "$word" ]; then
          if [ "$target" -eq 1 ]; then
            target=0
          else
            words+=("$word")
          fi
          word=""
          open=0
        fi
        target=0
        if [ "${#words[@]}" -gt 0 ]; then
          whole_suite_in "$depth" "${words[@]}" && return 0
          words=()
        fi
        ;;
      *)
        word+=$c
        ;;
    esac
  done
  if [ "$open" -eq 1 ] || [ -n "$word" ]; then
    if [ "$target" -eq 1 ]; then
      target=0
    else
      words+=("$word")
    fi
  fi
  if [ "${#words[@]}" -gt 0 ]; then
    whole_suite_in "$depth" "${words[@]}" && return 0
  fi
  return 1
}
whole_suite_in() {
  local depth=$1
  shift
  while [ "$#" -gt 0 ]; do
    case $1 in
      *=*)
        env_name "${1%%=*}" && shift || break
        ;;
      *) break ;;
    esac
  done
  [ "$#" -gt 0 ] || return 1
  local first=$1 prog=${1##*/} f has_c
  if [ "$first" = ./check ]; then
    [ "$#" -eq 1 ] && return 0
    [ "$2" = all ] && return 0
    if [ "$2" = test ]; then
      shift 2
      while [ "$#" -gt 0 ]; do
        case $1 in
          --shard | --shard=*) return 1 ;;
        esac
        shift
      done
      return 0
    fi
    return 1
  fi
  case $prog in
    cargo)
      shift
      cargo_test_whole "$@"
      ;;
    ap)
      shift
      ap_check_whole "$@"
      ;;
    bash | sh)
      [ "$depth" -lt 4 ] || return 1
      shift
      while [ "$#" -gt 0 ]; do
        f=$1
        if [ "$f" = -o ] || [ "$f" = +o ]; then
          shift
          [ "$#" -gt 0 ] && shift
          continue
        fi
        case $f in
          --* | - | +*) break ;;
          -?*) ;;
          *) break ;;
        esac
        has_c=0
        case ${f#-} in *c*) has_c=1 ;; esac
        shift
        if [ "$has_c" -eq 1 ]; then
          [ "$#" -gt 0 ] || return 1
          script_check "$((depth + 1))" "$1"
          return $?
        fi
      done
      return 1
      ;;
    *) return 1 ;;
  esac
}
case ${ONT_ROLE-} in
  implementer | fixer | verifier)
    if whole_suite_in 0 "${cmd[@]}"; then
      printf '%s\n' '{"error":{"code":"whole_suite_refused","field":"command","detail":null}}' >&2
      exit 2
    fi
    ;;
esac
# A stage's own cap (AP_CHECK_MAX_SECONDS, whole seconds from 1): the timeout never goes past it.
case ${AP_CHECK_MAX_SECONDS-} in
'' | *[!0-9]* | 0*) ;;
*)
  if [ "${#AP_CHECK_MAX_SECONDS}" -le 5 ] && [ "$timeout" -gt "$AP_CHECK_MAX_SECONDS" ]; then
    timeout=$AP_CHECK_MAX_SECONDS
  fi
  ;;
esac
left=$((deadline - $(date +%s)))
[ "$left" -ge 1 ] || exit 124
[ "$left" -ge "$timeout" ] || timeout=$left
cd -- "$cwd" || exit 127
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 AP_CHECK_HOST=pc
exec "$python" -I -c '
import os, signal, socket, subprocess, sys, time
sock_path, timeout_s, deadline_s, cmd = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4:]
t_deadline = min(time.time() + timeout_s, float(deadline_s))
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
try:
    d, b = os.path.split(sock_path)
    cwd_fd = os.open(".", os.O_RDONLY)
    try:
        if d: os.chdir(d)
        s.connect(b)
    finally: os.fchdir(cwd_fd); os.close(cwd_fd)
    s.sendall(f"{timeout_s}\n".encode())
    buf = b""
    while b"\n" not in buf and len(buf) < 256:
        chunk = s.recv(256)
        if not chunk: break
        buf += chunk
except OSError as e:
    sys.stderr.write(f"ap check: pc: build gate unavailable ({e})\n"); sys.exit(3)
line = buf.split(b"\n", 1)[0].decode("ascii", "replace").strip()
parts = line.split()
if not parts: sys.stderr.write("ap check: pc: build gate closed\n"); sys.exit(3)
if parts[0] == "timeout": sys.exit(124)
if parts[0] == "queue_timeout": sys.stderr.write("ap check: pc: pc_queue_timeout\n"); sys.exit(75)
if parts[0] == "memory_low":
    a, m = (parts[1] if len(parts) > 1 else "0"), (parts[2] if len(parts) > 2 else "0")
    sys.stderr.write(f"ap check: pc: pc_memory_low ({a} MB available, need {m} MB)\n"); sys.exit(75)
if parts[0] != "ok" or len(parts) != 2 or not parts[1].isdigit():
    sys.stderr.write(f"ap check: pc: build gate error ({line})\n"); sys.exit(3)
left_f = t_deadline - time.time()
if left_f <= 0: sys.exit(124)
rem, env = max(1, int(round(left_f))), dict(os.environ)
env["CARGO_BUILD_JOBS"] = parts[1]
if cmd[0] == "cargo" and os.path.isdir("engine") and not os.path.islink("engine") and not os.path.islink("ci") and os.path.isfile("ci/engine.sh") and not os.path.islink("ci/engine.sh"):
    run_cmd = ["timeout", "-k", "10", str(rem), "bash", "-c", "e=$(bash ci/engine.sh) || exit $?; [ -z \"$e\" ] || export ONT_BIN=$e; exec \"$@\"", "ap-check-engine", *cmd]
else:
    run_cmd = ["timeout", "-k", "10", str(rem), *cmd]
# An empty input: timeout puts the command into a background process group, and one that reads the terminal of a CLI there is stopped.
child = subprocess.Popen(run_cmd, env=env, stdin=subprocess.DEVNULL, pass_fds=(s.fileno(),))
def fwd(sig, _):
    try: child.send_signal(sig)
    except OSError: pass
for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP): signal.signal(sig, fwd)
rc = child.wait(); s.close(); sys.exit(128 - rc if rc < 0 else rc)
' "$build_sock" "$timeout" "$deadline" "${cmd[@]}"
EOF
} > "$run/bin/ap" && chmod 0755 -- "$run/bin/ap" || bad "ap"

# Build gate limits from `hosts.pc` (specs/ap/run.md R61), defaulting to check.rs defaults when absent.
build_max_slots=3 build_cargo_jobs=6 build_min_available_mb=2048 build_slot_wait_seconds=180
if [ -f "$in/extra/build-limits" ] && [ ! -L "$in/extra/build-limits" ]; then
  while IFS='=' read -r bk bv; do
    case $bv in '' | *[!0-9]*) continue ;; esac
    bv=$((10#$bv))
    case $bk in
      max_slots) [ "$bv" -ge 1 ] && [ "$bv" -le 32 ] && build_max_slots=$bv ;;
      cargo_jobs) [ "$bv" -ge 1 ] && [ "$bv" -le 64 ] && build_cargo_jobs=$bv ;;
      min_available_mb) [ "$bv" -le 1048576 ] && build_min_available_mb=$bv ;;
      slot_wait_seconds) [ "$bv" -le 3600 ] && build_slot_wait_seconds=$bv ;;
    esac
  done < "$in/extra/build-limits"
fi

# The build gate (specs/ap/run.md R61): runs outside the sandbox on a socket in the same read-only
# socket directory (`/ap-egress/ap-build.sock`), so the stage gains no writable host path while every
# `ap check` call acquires a shared FIFO build slot under `<work>/locks`, checks `MemAvailable` against
# `min_available_mb`, records `<key>` in the held slot for the probe, and receives `CARGO_BUILD_JOBS`.
build_gate='import fcntl, os, select, signal, socket, sys, threading, time
sock_path, locks_dir, stage_key = sys.argv[1], sys.argv[2], sys.argv[3]
max_slots, min_avail_mb, cargo_jobs, wait_limit = (int(x) for x in sys.argv[4:8])
def mem_avail():
    try:
        with open("/proc/meminfo", "r", encoding="ascii", errors="ignore") as f:
            for l in f:
                if l.startswith("MemAvailable:"):
                    p = l.split()
                    if len(p) >= 2 and p[1].isdigit(): return int(p[1]) // 1024
    except OSError: pass
    return None
def gone(c):
    try:
        r, _, _ = select.select([c], [], [], 0)
        return bool(r) and len(c.recv(1, socket.MSG_PEEK)) == 0
    except OSError: return True
def handle(c):
    qfd = sfd = None
    try:
        c.settimeout(5.0); buf = b""
        while b"\n" not in buf and len(buf) < 64:
            ch = c.recv(64)
            if not ch: return
            buf += ch
        c.settimeout(None)
        raw = buf.split(b"\n", 1)[0].decode("ascii", "ignore").strip()
        if not raw.isdigit(): c.sendall(b"error\n"); return
        ct = int(raw)
        if ct < 1: c.sendall(b"timeout\n"); return
        t0 = time.monotonic(); qd = t0 + min(wait_limit, ct); td = t0 + ct
        qfd = os.open(os.path.join(locks_dir, "build-queue.lock"), os.O_CREAT | os.O_RDWR | os.O_CLOEXEC, 0o600)
        while True:
            if gone(c): return
            try: fcntl.flock(qfd, fcntl.LOCK_EX | fcntl.LOCK_NB); break
            except OSError:
                now = time.monotonic()
                if now >= td: c.sendall(b"timeout\n"); return
                if now >= qd: c.sendall(b"queue_timeout\n"); return
                time.sleep(min(0.05, max(0.01, qd - now)))
        while True:
            if gone(c): return
            held, free_fd = 0, None
            for i in range(max_slots):
                fd = os.open(os.path.join(locks_dir, f"build-slot.{i}"), os.O_CREAT | os.O_RDWR | os.O_CLOEXEC, 0o600)
                try: fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except OSError: os.close(fd); held += 1; continue
                if free_fd is None: free_fd = fd
                else: os.close(fd)
            avail = mem_avail()
            mem_ok = True if min_avail_mb == 0 else (avail is not None and held < min(max_slots, avail // min_avail_mb))
            if free_fd is not None and mem_ok:
                sfd = free_fd; os.lseek(sfd, 0, os.SEEK_SET); os.ftruncate(sfd, 0)
                os.write(sfd, (stage_key + "\n").encode("ascii")); os.close(qfd); qfd = None
                c.sendall(f"ok {cargo_jobs}\n".encode("ascii"))
                while c.recv(64): pass
                return
            if free_fd is not None: os.close(free_fd)
            now = time.monotonic()
            if now >= td: c.sendall(b"timeout\n"); return
            if now >= qd:
                c.sendall(("queue_timeout\n" if free_fd is None else f"memory_low {0 if avail is None else avail} {min_avail_mb}\n").encode("ascii")); return
            time.sleep(min(0.25, max(0.01, qd - now)))
    except OSError: pass
    finally:
        if qfd is not None: os.close(qfd)
        if sfd is not None: os.close(sfd)
        try: c.close()
        except OSError: pass
ppid = os.getppid(); d, b = os.path.split(sock_path); os.chdir(d)
try: os.unlink(b)
except FileNotFoundError: pass
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM); srv.bind(b); os.chmod(b, 0o600); srv.listen(32); srv.settimeout(1.0)
def stop(_, __):
    try: os.unlink(b)
    except OSError: pass
    os._exit(0)
for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP): signal.signal(sig, stop)
while True:
    if os.getppid() != ppid: stop(0, None)
    try: conn, _ = srv.accept()
    except OSError: continue
    threading.Thread(target=handle, args=(conn,), daemon=True).start()
'
build_sock=$run/sock/ap-build.sock
( exec "$python" -I -c "$build_gate" "$build_sock" "$work/locks" "$key" "$build_max_slots" "$build_min_available_mb" "$build_cargo_jobs" "$build_slot_wait_seconds" </dev/null >/dev/null 2>&1 9>&- ) &
build_gate_pid=$!
for _ in $(seq 1 100); do [ -S "$build_sock" ] && break; kill -0 "$build_gate_pid" 2>/dev/null || break; sleep 0.1; done
[ -S "$build_sock" ] || bad "build gate"

# The proxy (pc-egress): its outside part here, outside the sandbox, on a socket in the directory the look
# sees; the nonce is in its arguments and its error file only, which no view holds. Its lines go to
# <work>/egress/<nonce>.lines (mode 0600).
sockfile=$run/sock/ap-egress.sock
prog=$(cat -- "$in/extra/egress.py") || bad "proxy"
( umask 077; : >> "$lines" ) || bad "proxy"
( exec python3 -I -c "$prog" outside "$sockfile" "$nonce" "$role" "$names" "$ranges" </dev/null >/dev/null 2>>"$lines" 9>&- ) &
outside_pid=$!
for _ in $(seq 1 100); do [ -S "$sockfile" ] && break; kill -0 "$outside_pid" 2>/dev/null || break; sleep 0.1; done
[ -S "$sockfile" ] || bad "proxy"

# What a sandbox of this script sees of the PC (check.md R8), and nothing else: the system's programs
# read-only at their own paths; the toolchain of the login environment; the CLI's program and what it
# resolves to; python3 where it is outside the system's directories (the proxy's inside part runs in
# the look's own network namespace, which has the loopback alone).
rustup_home=${RUSTUP_HOME:-$HOME/.rustup}
cargo_bin=${CARGO_HOME:-$HOME/.cargo}/bin
ont=$(found ont) || ont=
bun=$(found bun) || bun=
claude=$(found "$kind") || bad "$kind"
system() { case $1 in /usr/* | /etc/* | /bin/* | /sbin/* | /lib/* | /lib32/* | /lib64/* | /libx32/* | "$rustup_home"/* | "$cargo_bin"/*) return 0 ;; esac; return 1; }
view=(--tmpfs /tmp --ro-bind /usr /usr --ro-bind /etc /etc)
for p in /bin /sbin /lib /lib32 /lib64 /libx32; do
  if [ -L "$p" ]; then
    view+=(--symlink "$(readlink -- "$p")" "$p")
  elif [ -d "$p" ]; then
    view+=(--ro-bind "$p" "$p")
  fi
done
for p in "$rustup_home" "$cargo_bin"; do
  case $p in /*) [ ! -d "$p" ] || view+=(--ro-bind "$p" "$p") ;; esac
done
[ -z "$ont" ] || system "$ont" || view+=(--ro-bind "$ont" "$ont")
if [ -n "$bun" ]; then
  system "$bun" || view+=(--ro-bind "$bun" "$bun")
  bun_resolved=$(readlink -f -- "$bun") || bun_resolved=$bun
  [ "$bun_resolved" = "$bun" ] || system "$bun_resolved" || view+=(--ro-bind "$bun_resolved" "$bun_resolved")
fi
resolved=$(readlink -f -- "$claude") || resolved=$claude
system "$claude" || view+=(--ro-bind "$claude" "$claude")
[ "$resolved" = "$claude" ] || system "$resolved" || view+=(--ro-bind "$resolved" "$resolved")
# Codex's two helpers, beside the program it resolves to, are seen beside the program as found
# (specs/ap/run-limits.md R16): each only where a regular, executable file.
if [ "$kind" = codex ]; then
  for helper in codex-code-mode-host codex-exec-server; do
    src=$(dirname -- "$resolved")/$helper dst=$(dirname -- "$claude")/$helper
    if [ -f "$src" ] && [ ! -L "$src" ] && [ -x "$src" ]; then
      { [ "$src" = "$dst" ] && system "$dst"; } || view+=(--ro-bind "$src" "$dst")
    fi
  done
fi
system "$python" || view+=(--ro-bind "$python" "$python")
view+=(--dev /dev --proc /proc)
ns=(--unshare-user --uid 0 --gid 0 --unshare-pid --unshare-net --die-with-parent --new-session)

# Every stage's cargo (specs/ap/run.md R59, R84): when the tree holds Cargo.toml and Cargo.lock
# (and/or engine/Cargo.toml and engine/Cargo.lock), populate `$work/cargo-home` with a locked
# `cargo fetch` inside a sealed fetch sandbox (tree read-only, cwd `/tmp`, only `$work/cargo-home`
# writable, serialized under `$work/locks/cargo-fetch.lock`), after an offline check. Then bind
# `registry` (and `git` where readable) read-only into `$scratch/cargo`, with `CARGO_HOME` set to
# `$scratch/cargo` and `CARGO_NET_OFFLINE=true`, from `$work/cargo-home` when it holds a readable
# registry, else from the stage account's own `CARGO_HOME` (`${CARGO_HOME:-$account_home/.cargo}`).
# Nothing else of either cargo home is bound or copied (no credentials file, no config).
readable_dir() {
  [ -n "$1" ] && [ "$(readlink -f -- "$1" 2>/dev/null)" = "$1" ] &&
    [ -d "$1" ] && [ ! -L "$1" ] && [ -r "$1" ] && [ -x "$1" ]
}
cargo_cache=$work/cargo-home
fetch_ok=1
manifests=()
if [ -f "$tree/Cargo.toml" ] && [ ! -L "$tree/Cargo.toml" ] && [ -f "$tree/Cargo.lock" ] && [ ! -L "$tree/Cargo.lock" ]; then
  manifests+=("$tree/Cargo.toml")
fi
if [ -d "$tree/engine" ] && [ ! -L "$tree/engine" ] &&
  [ -f "$tree/engine/Cargo.toml" ] && [ ! -L "$tree/engine/Cargo.toml" ] &&
  [ -f "$tree/engine/Cargo.lock" ] && [ ! -L "$tree/engine/Cargo.lock" ]; then
  manifests+=("$tree/engine/Cargo.toml")
fi
if [ "${#manifests[@]}" -gt 0 ] && cargo_prog=$(found cargo); then
  mkdir -p -- "$cargo_cache" || bad "work directory"
  fetch_view=("${view[@]}")
  system "$cargo_prog" || fetch_view+=(--ro-bind "$cargo_prog" "$cargo_prog")
  fetch_ns=(--unshare-user --uid 0 --gid 0 --unshare-pid --die-with-parent --new-session)
  resolv=()
  r=$(readlink -f /etc/resolv.conf 2>/dev/null) || r=
  case $r in /etc/* | '') ;; /*) [ ! -f "$r" ] || resolv=(--ro-bind "$r" "$r") ;; esac
  exec 8>"$work/locks/cargo-fetch.lock" || bad "lock"
  left=$((start + limit - $(date +%s)))
  [ "$left" -ge 1 ] || { exec 8>&-; bad "time"; }
  fetch_wait=$((left < 180 ? left : 180))
  if flock -w "$fetch_wait" 8; then
    for manifest in "${manifests[@]}"; do
      left=$((start + limit - $(date +%s)))
      if [ "$left" -lt 1 ]; then fetch_ok=0; break; fi
      fetch_left=$((left < 180 ? left : 180))
      if ! timeout -k 10 "$fetch_left" nice -n 10 bwrap "${ns[@]}" "${fetch_view[@]}" \
        --ro-bind "$tree" "$tree" --ro-bind "$repo" "$tree/.git" --bind "$cargo_cache" "$cargo_cache" --remount-ro / \
        --setenv CARGO_HOME "$cargo_cache" --setenv RUSTUP_HOME "$rustup_home" --setenv TMPDIR /tmp \
        --unsetenv CARGO_NET_OFFLINE --unsetenv CARGO_TARGET_DIR \
        --chdir /tmp -- cargo fetch --locked --offline --manifest-path "$manifest" </dev/null >/dev/null 2>&1 8>&- 9>&-; then
        left=$((start + limit - $(date +%s)))
        if [ "$left" -lt 1 ]; then fetch_ok=0; break; fi
        fetch_left=$((left < 180 ? left : 180))
        if ! timeout -k 10 "$fetch_left" nice -n 10 bwrap "${fetch_ns[@]}" "${fetch_view[@]}" ${resolv[@]+"${resolv[@]}"} \
          --ro-bind "$tree" "$tree" --ro-bind "$repo" "$tree/.git" --bind "$cargo_cache" "$cargo_cache" --remount-ro / \
          --setenv CARGO_HOME "$cargo_cache" --setenv RUSTUP_HOME "$rustup_home" --setenv TMPDIR /tmp \
          --unsetenv CARGO_NET_OFFLINE --unsetenv CARGO_TARGET_DIR \
          --chdir /tmp -- cargo fetch --locked --manifest-path "$manifest" </dev/null >/dev/null 2>&1 8>&- 9>&-; then
          fetch_ok=0
          say "cargo: fetch failed for ${manifest#"$tree"/}"
        fi
      fi
    done
  else
    fetch_ok=0
    say "cargo: fetch lock timed out"
  fi
  exec 8>&-
fi
own_cargo=${CARGO_HOME:-$account_home/.cargo}
case $own_cargo in /?*) own_cargo=${own_cargo%/} ;; *) own_cargo= ;; esac
cargo_src=
if [ "$fetch_ok" -eq 1 ] && readable_dir "$cargo_cache/registry"; then
  cargo_src=$cargo_cache
elif [ -n "$own_cargo" ] && readable_dir "$own_cargo/registry"; then
  cargo_src=$own_cargo
fi
cargo_binds=() cargo_env=()
if [ -n "$cargo_src" ]; then
  mkdir -m 0700 -- "$run/scratch/cargo" || bad "work directory"
  cargo_env=(--setenv CARGO_HOME "$scratch/cargo" --setenv CARGO_NET_OFFLINE true)
  for sub in registry git; do
    if readable_dir "$cargo_src/$sub"; then
      mkdir -m 0700 -- "$run/scratch/cargo/$sub" || bad "work directory"
      cargo_binds+=(--ro-bind "$cargo_src/$sub" "$scratch/cargo/$sub")
    elif [ "$cargo_src" = "$own_cargo" ]; then
      say "cargo: this account's $sub cannot be read here; the stage goes on without it"
    fi
  done
elif [ "$role" = implementer ] || [ "$role" = fixer ]; then
  say "cargo: this account's registry cannot be read here; cargo stays online through the proxy"
fi

# Every stage's bun (specs/ap/run.md R59, R84, matching specs/ap/check.md R18): when the tree
# holds regular non-symlink `bun.lock` files (outside `.git`, `imported`, `target` and
# `node_modules`), populate `$work/bun-cache/$key` with `bun install --frozen-lockfile --ignore-scripts`
# inside a sealed fetch sandbox (tree read-only, cwd `/tmp`, only the lock copy and
# `$work/bun-cache/$key` writable, no cargo home, cleared env with PATH/HOME/BUN_INSTALL_CACHE_DIR/TMPDIR,
# covered by the key's lock `$work/locks/$key` already held for the stage, at most 300 seconds across
# all locks of the tree), after an offline `--unshare-net` check so warm caches skip the network. A
# lock's copy holds only `bun.lock`, every `package.json` under its directory (outside `.git` and
# `node_modules`) and each regular file a `file:` dependency names inside that directory (refusing
# any `.npmrc`, `bunfig.toml`, `.env` or `.env.*` of any letter case, directly or through a link, and
# removing any such name before bun starts). Any failed or impossible fetch says so on standard error
# and never stops the stage. A tree without a `bun.lock` skips all of this.
bun_copy() {
  local top f spec p real rest
  top=$(readlink -f -- "$1") && mkdir -p -- "$2" && cp -- "$1/bun.lock" "$2/bun.lock" || return 1
  while IFS= read -r -d '' f; do
    mkdir -p -- "$2/${f%/*}" && cp -- "$1/$f" "$2/$f" || return 1
    while IFS= read -r spec; do
      spec=${spec#\"} spec=${spec%\"}
      spec=${spec#*:}
      case $spec in /*) p=$spec ;; *) p=$1/${f%/*}/$spec ;; esac
      real=$(readlink -m -- "$p") || return 1
      case $real in "$top" | "$top"/*) ;; *) return 2 ;; esac
      for rest in "$spec" "${real#"$top"}"; do
        case /$rest/ in
          */.[nN][pP][mM][rR][cC]/* | */[bB][uU][nN][fF][iI][gG].[tT][oO][mM][lL]/* | */.[eE][nN][vV]/* | */.[eE][nN][vV].*/*) return 2 ;;
        esac
      done
      [ ! -f "$real" ] || { mkdir -p -- "$2/$(dirname -- "${real#"$top"/}")" && cp -- "$real" "$2/${real#"$top"/}"; } || return 1
    done < <(grep -oE '"(file|link):[^"]*"' -- "$1/$f")
  done < <(cd -- "$1" && find . \( -name .git -o -name node_modules \) -prune -o -name package.json -type f -print0)
  find "$2" \( -iname .npmrc -o -iname bunfig.toml -o -iname .env -o -iname '.env.*' \) -prune -exec rm -rf -- {} + || return 1
}
bun_cache=$work/bun-cache/$key
bun_locks=()
while IFS= read -r -d '' lock; do
  bun_locks+=("$lock")
done < <(find "$tree" \( -name .git -o -name imported -o -name target -o -name node_modules \) -prune -o -name bun.lock -type f -print0 | LC_ALL=C sort -z)
bun_binds=() bun_env=()
if [ "${#bun_locks[@]}" -gt 0 ]; then
  if [ -z "$bun" ]; then
    say "bun: not found here; the stage goes on without it"
  elif ! mkdir -p -- "$bun_cache" 2>/dev/null; then
    say "bun: cache directory unavailable"
  else
    bun_fetched_any=0
    bun_fetch_ns=(--unshare-user --uid 0 --gid 0 --unshare-pid --die-with-parent --new-session)
    bun_resolv=()
    r=$(readlink -f /etc/resolv.conf 2>/dev/null) || r=
    case $r in /etc/* | '') ;; /*) [ ! -f "$r" ] || bun_resolv=(--ro-bind "$r" "$r") ;; esac
    bun_deadline=$(($(date +%s) + 300))
    n=0
    for lock in "${bun_locks[@]}"; do
      n=$((n + 1)) dir=${lock%/bun.lock} copy=$tmp/bun/$n
      rel=${dir#"$tree"} rel=${rel#/}
      rel=${rel:-.}
      now_s=$(date +%s)
      bun_left=$((bun_deadline - now_s))
      left=$((start + limit - now_s))
      if [ "$bun_left" -lt 1 ]; then
        say "bun: fetch skipped for $rel: budget exceeded"
        continue
      fi
      if [ "$left" -lt 1 ]; then
        say "bun: fetch timed out for $rel"
        continue
      fi
      bun_copy "$dir" "$copy"
      case $? in
      0)
        now_s=$(date +%s)
        bun_left=$((bun_deadline - now_s))
        left=$((start + limit - now_s))
        if [ "$bun_left" -lt 1 ]; then
          say "bun: fetch skipped for $rel: budget exceeded"
        elif [ "$left" -lt 1 ]; then
          say "bun: fetch timed out for $rel"
        else
          fetch_left=$bun_left
          [ "$fetch_left" -le 180 ] || fetch_left=180
          [ "$fetch_left" -le "$left" ] || fetch_left=$left
          if timeout -k 10 "$fetch_left" nice -n 10 bwrap "${ns[@]}" "${view[@]}" \
            --ro-bind "$tree" "$tree" --ro-bind "$repo" "$tree/.git" \
            --bind "$copy" "/tmp/bun/$n" --bind "$bun_cache" "$bun_cache" --remount-ro / \
            --clearenv --setenv PATH "$PATH" --setenv HOME /tmp \
            --setenv BUN_INSTALL_CACHE_DIR "$bun_cache" --setenv TMPDIR /tmp \
            --chdir /tmp -- "$bun" install --frozen-lockfile --ignore-scripts --offline --cwd "/tmp/bun/$n" </dev/null >/dev/null 2>&1 9>&-; then
            bun_fetched_any=1
          else
            now_s=$(date +%s)
            bun_left=$((bun_deadline - now_s))
            left=$((start + limit - now_s))
            if [ "$bun_left" -lt 1 ]; then
              say "bun: fetch timed out for $rel: budget exceeded"
            elif [ "$left" -lt 1 ]; then
              say "bun: fetch timed out for $rel"
            else
              fetch_left=$bun_left
              [ "$fetch_left" -le 180 ] || fetch_left=180
              [ "$fetch_left" -le "$left" ] || fetch_left=$left
              step_start=$(date +%s)
              timeout -k 10 "$fetch_left" nice -n 10 bwrap "${bun_fetch_ns[@]}" "${view[@]}" ${bun_resolv[@]+"${bun_resolv[@]}"} \
                --ro-bind "$tree" "$tree" --ro-bind "$repo" "$tree/.git" \
                --bind "$copy" "/tmp/bun/$n" --bind "$bun_cache" "$bun_cache" --remount-ro / \
                --clearenv --setenv PATH "$PATH" --setenv HOME /tmp \
                --setenv BUN_INSTALL_CACHE_DIR "$bun_cache" --setenv TMPDIR /tmp \
                --chdir /tmp -- "$bun" install --frozen-lockfile --ignore-scripts --cwd "/tmp/bun/$n" </dev/null >/dev/null 2>&1 9>&-
              brc=$?
              if [ "$brc" -eq 0 ]; then
                bun_fetched_any=1
              else
                now_s=$(date +%s)
                case $brc in
                124 | 137)
                  if [ $((now_s - step_start)) -ge "$fetch_left" ]; then
                    if [ "$bun_deadline" -le "$now_s" ]; then
                      say "bun: fetch timed out for $rel: budget exceeded"
                    else
                      say "bun: fetch timed out for $rel"
                    fi
                  else
                    say "bun: fetch failed for $rel: exit $brc"
                  fi
                  ;;
                *)
                  say "bun: fetch failed for $rel: exit $brc"
                  ;;
                esac
              fi
            fi
          fi
        fi
        ;;
      2)
        say "bun: fetch $rel: dependency outside"
        ;;
      *)
        say "bun: fetch $rel: copy failed"
        ;;
      esac
      clean "$copy"
    done
    clean "$tmp/bun"
    if [ "$bun_fetched_any" -eq 1 ] && readable_dir "$bun_cache"; then
      bun_binds=(--ro-bind "$bun_cache" "$bun_cache")
      bun_env=(--setenv BUN_INSTALL_CACHE_DIR "$bun_cache")
    fi
  fi
fi

# The look's sign-in (specs/ap/run.md R59, as specs/ap/run-limits.md R15 makes its own): never the
# account's .credentials.json, which holds the refresh token, but a file derived from it under tmp/<id>
# (mode 0600, without refreshToken and refreshTokenExpiresAt, padded with spaces to a multiple of 4,096
# bytes), read-only at <home>/.credentials.json. Every 30 seconds until the look's end, outside the
# sandbox, the account's own CLI renews the sign-in (R85) when the token ends within 210 seconds (at most
# once in 60 seconds), and the derived file is rewritten in place when it differs: the same inode, never
# a rename, which a read-only bind of one file would not show. The program prints nothing of the file but
# the number `expiresAt`; neither it nor the renewal writes to standard error or the lines file.
signin='import json, math, os, sys

LIMIT = 65536
BLOCK = 4096


def source(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        data = b""
        while len(data) <= LIMIT:
            part = os.read(fd, LIMIT + 1 - len(data))
            if not part:
                break
            data += part
    finally:
        os.close(fd)
    if len(data) > LIMIT:
        raise ValueError
    whole = json.loads(data)
    oauth = whole.get("claudeAiOauth") if isinstance(whole, dict) else None
    token = oauth.get("accessToken") if isinstance(oauth, dict) else None
    if not isinstance(token, str) or not token:
        raise ValueError
    return whole, oauth


def derived(whole, oauth):
    kept = {k: v for k, v in oauth.items() if k not in ("refreshToken", "refreshTokenExpiresAt")}
    text = json.dumps({**whole, "claudeAiOauth": kept}, separators=(",", ":"), ensure_ascii=False).encode()
    return text + b" " * (-len(text) % BLOCK)


def write_all(fd, text):
    done = 0
    while done < len(text):
        done += os.write(fd, text[done:])


def main():
    word = sys.argv[1]
    whole, oauth = source(sys.argv[2])
    if word == "expires":
        v = oauth.get("expiresAt")
        ok = isinstance(v, (int, float)) and not isinstance(v, bool) and math.isfinite(v)
        print(int(v) if ok else "-")
        return 0
    text = derived(whole, oauth)
    if word == "new":
        fd = os.open(sys.argv[3], os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_WRONLY | os.O_CLOEXEC, 0o600)
        try:
            os.fchmod(fd, 0o600)
            write_all(fd, text)
        finally:
            os.close(fd)
        return 0
    if word == "keep":
        fd = os.open(sys.argv[3], os.O_RDWR | os.O_NOFOLLOW | os.O_CLOEXEC)
        try:
            held = b""
            while len(held) <= len(text):
                part = os.read(fd, len(text) + 1 - len(held))
                if not part:
                    break
                held += part
            if held != text:
                os.lseek(fd, 0, os.SEEK_SET)
                write_all(fd, text)
                if os.fstat(fd).st_size != len(text):
                    os.ftruncate(fd, len(text))
        finally:
            os.close(fd)
        return 0
    return 2


try:
    sys.exit(main())
except Exception:
    sys.exit(1)
'
signin_at=0
# The account's own refresh when the token ends within 210 seconds and none ran in the last 60.
near_end() {
  local e now
  e=$("$python" -I -c "$signin" expires "$cfg/.credentials.json" </dev/null 2>/dev/null) || return 0
  case ${e#-} in '' | *[!0-9]*) return 0 ;; esac
  now=$(date +%s)
  [ "$e" -le $((now * 1000 + 210000)) ] 2>/dev/null && [ $((now - signin_at)) -ge 60 ] || return 0
  signin_at=$now
  # The renewal (specs/ap/run.md R85). Not `claude auth status` alone: the installed CLI's `auth status`
  # leaves a token past its end as it was, while one print call renews it. One word to the smallest
  # model, in a scratch directory under the configuration directory (removed with the session the CLI
  # saved for it there), bounded, its output discarded.
  local d
  d=$(mktemp -d "$cfg/ap-renew.XXXXXXXX" 2>/dev/null) || return 0
  ( cd -- "$d" && CLAUDE_CONFIG_DIR="$cfg" timeout 30 "$claude" --print --model haiku --strict-mcp-config --disable-slash-commands ok </dev/null >/dev/null 2>&1 )
  rm -rf -- "$d" "$cfg/projects/$(printf '%s' "$d" | tr -c 'A-Za-z0-9' '-')" 2>/dev/null
  return 0
}
if [ "$kind" = claude ] && { [ -e "$cfg/.credentials.json" ] || [ -L "$cfg/.credentials.json" ]; }; then
  near_end
  "$python" -I -c "$signin" new "$cfg/.credentials.json" "$run/sign-in" </dev/null >/dev/null 2>&1 || bad "sign-in"
  credentials=(--ro-bind "$run/sign-in" "$home/.credentials.json" ${credentials[@]+"${credentials[@]}"})
  (
    while sleep 30; do
      [ "$(date +%s)" -le $((start + limit + 10)) ] && kill -0 $$ 2>/dev/null || break
      near_end
      "$python" -I -c "$signin" keep "$cfg/.credentials.json" "$run/sign-in" </dev/null >/dev/null 2>&1
    done
  ) </dev/null >/dev/null 2>&1 9>&- &
  signin_pid=$!
fi

# The sign-in of an `agy` or a `codex` stage (specs/ap/run.md R79, R80, specs/ap/run-limits.md R22): the
# account's file is read once, without following a link (one JSON object of at most 65,536 bytes), and
# a copy without any refresh token is made under tmp/<id> (mode 0600), bound read-only into this
# run's view alone. The account's file is never bound, written or renamed. For `agy`, when its token ends
# at or before now + the seconds given + 10 (run-limits.md R21 (a) to (f), on this side), the CLI first
# renews a copy of it in a renewal home outside every view, which goes at every outcome; for `codex`
# nothing is renewed. A missing, linked, oversized or unparsable file ends this side (exit 3).
derive='import calendar, copy, datetime, json, os, re, shutil, signal, stat, subprocess, sys, time

LIMIT = 65536
PAST = "2000-01-01T00:00:00Z"
END = re.compile(r"([0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{2}):([0-9]{2}):([0-9]{2})(?:\.[0-9]{1,9})?(Z|[+-][0-9]{2}:[0-9]{2})")


def read(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise ValueError
        data = b""
        while len(data) <= LIMIT:
            part = os.read(fd, LIMIT + 1 - len(data))
            if not part:
                break
            data += part
    finally:
        os.close(fd)
    if len(data) > LIMIT:
        raise ValueError
    whole = json.loads(data, parse_constant=refuse)
    if not isinstance(whole, dict):
        raise ValueError
    return whole


def refuse(constant):
    raise ValueError


def stop(number, frame):
    sys.exit(1)


def write(path, whole):
    fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_WRONLY | os.O_CLOEXEC, 0o600)
    try:
        os.fchmod(fd, 0o600)
        data = json.dumps(whole, separators=(",", ":"), ensure_ascii=False, allow_nan=False).encode()
        done = 0
        while done < len(data):
            done += os.write(fd, data[done:])
    finally:
        os.close(fd)


def seconds(text):
    m = END.fullmatch(text) if isinstance(text, str) else None
    if m is None:
        return None
    y, mo, d, h, mi, se = (int(m.group(i)) for i in range(1, 7))
    zone = m.group(7)
    offset = 0
    if zone != "Z":
        oh, om = int(zone[1:3]), int(zone[4:6])
        if oh > 23 or om > 59:
            return None
        offset = (oh * 3600 + om * 60) * (1 if zone[0] == "+" else -1)
    try:
        local = calendar.timegm(datetime.datetime(y, mo, d, h, mi, se).timetuple())
    except ValueError:
        return None
    return local - offset if local - offset >= 0 else None


def where(whole):
    inner = whole.get("token")
    if isinstance(inner, dict) and "expiry" in inner:
        return inner
    return whole if "expiry" in whole else None


def end_of(whole):
    holder = where(whole)
    return None if holder is None else seconds(holder["expiry"])


def access(whole):
    inner = whole.get("token")
    holder = inner if isinstance(inner, dict) and "access_token" in inner else whole
    token = holder.get("access_token")
    return isinstance(token, str) and token != ""


def renewed(whole, bound, renew):
    end = end_of(whole)
    if end is None or end > time.time() + bound + 10:
        return whole
    holder = copy.deepcopy(whole)
    where(holder)["expiry"] = PAST
    child = None
    try:
        os.mkdir(renew, 0o700)
        os.mkdir(renew + "/.gemini", 0o700)
        os.mkdir(renew + "/.gemini/antigravity-cli", 0o700)
        write(renew + "/.gemini/antigravity-cli/antigravity-oauth-token", holder)
        child = subprocess.Popen(
            ["env", "-i", "PATH=" + os.environ.get("PATH", ""), "HOME=" + renew,
             "AGY_CLI_DISABLE_AUTO_UPDATE=1", "agy", "--print", "/usage"],
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            start_new_session=True)
        try:
            child.wait(timeout=60)
        except subprocess.TimeoutExpired:
            os.killpg(child.pid, signal.SIGKILL)
            child.wait()
        made = read(renew + "/.gemini/antigravity-cli/antigravity-oauth-token")
        new = end_of(made)
        if new is not None and new > time.time() and new > end and access(made):
            return made
    except Exception:
        pass
    finally:
        # A stop during the call ends the CLI too: nothing of it outlives this program.
        if child is not None and child.poll() is None:
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except OSError:
                pass
            child.wait()
    return whole


def main():
    for number in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
        signal.signal(number, stop)
    word, source, target = sys.argv[1:4]
    whole = read(source)
    if word == "codex":
        whole.pop("refresh_token", None)
        tokens = whole.get("tokens")
        if isinstance(tokens, dict):
            tokens["refresh_token"] = ""
    elif word == "agy":
        renew = sys.argv[5]
        try:
            whole = renewed(whole, int(sys.argv[4]), renew)
        finally:
            shutil.rmtree(renew, ignore_errors=True)
        whole.pop("refresh_token", None)
        inner = whole.get("token")
        if isinstance(inner, dict):
            inner.pop("refresh_token", None)
    else:
        return 2
    write(target, whole)
    return 0


try:
    sys.exit(main())
except Exception:
    sys.exit(1)
'
case $kind in
  codex)
    "$python" -I -c "$derive" codex "${CODEX_HOME:-$account_home/.codex}/auth.json" "$run/sign-in" </dev/null >/dev/null 2>&1 || bad "sign-in"
    credentials=(--ro-bind "$run/sign-in" "$home/auth.json")
    ;;
  agy)
    renew=$home.renew
    clean "$renew"
    "$python" -I -c "$derive" agy "$account_home/.gemini/antigravity-cli/antigravity-oauth-token" "$run/sign-in" "$limit" "$renew" </dev/null >/dev/null 2>&1
    signed=$?
    clean "$renew"
    [ "$signed" -eq 0 ] || bad "sign-in"
    credentials=(--ro-bind "$run/sign-in" "$home/.gemini/antigravity-cli/antigravity-oauth-token")
    ;;
esac

# The look's environment: the request's, then the settings of this script, so that they win.
port=$((20000 + RANDOM % 40000))
proxy=http://127.0.0.1:$port
setenv=(--clearenv)
for w in ${envw[@]+"${envw[@]}"}; do setenv+=(--setenv "${w%%=*}" "${w#*=}"); done
case $kind in
  claude) setenv+=(--setenv HOME "$HOME" --setenv CLAUDE_CONFIG_DIR "$home") ;;
  codex) setenv+=(--setenv HOME "$HOME" --setenv CODEX_HOME "$home") ;;
  agy) setenv+=(--setenv HOME "$home" --setenv AGY_CLI_DISABLE_AUTO_UPDATE 1
    --setenv RUSTUP_HOME "$rustup_home" --setenv CARGO_HOME "${CARGO_HOME:-$account_home/.cargo}") ;;
esac
setenv+=(--setenv PATH "/ap-bin:$PATH"
  --setenv TMPDIR "$scratch/tmp" --setenv CARGO_TARGET_DIR "$scratch/target"
  --setenv CARGO_BUILD_JOBS "$build_cargo_jobs"
  --setenv HTTPS_PROXY "$proxy" --setenv https_proxy "$proxy" --setenv HTTP_PROXY "$proxy" --setenv http_proxy "$proxy"
  --setenv NO_PROXY "127.0.0.1,localhost,::1" --setenv no_proxy "127.0.0.1,localhost,::1")
# An author's own CARGO_HOME and offline cargo, when its registry was bound, after the request's
# `CARGO_HOME`, so that they win; likewise BUN_INSTALL_CACHE_DIR when the tree's bun cache was bound.
setenv+=(${cargo_env[@]+"${cargo_env[@]}"} ${bun_env[@]+"${bun_env[@]}"})
# Before the CLI the proxy's inside part must say `ready` on the loopback of the look's namespace.
inner='exec 3< <(exec python3 -I -c "$1" inside "$2" "$3" 2>/dev/null); IFS= read -r line <&3 || exit 97; [ "$line" = ready ] || exit 97; exec 3<&-; shift 3; exec "$@"'

# A writer's tree is read-only at cwd (specs/ap/run.md R78): it writes only its home and its scratch.
treebind=--bind
[ "$role" = writer ] && treebind=--ro-bind
left=$((start + limit - $(date +%s)))
[ "$left" -ge 1 ] || bad "time"
# The CLI's input is a pipe, never a file: a file's path (it holds the nonce) shows in the look's own
# /proc/self/fd/0. The lock's descriptor is closed for the sandbox.
# An `agy` stage's prompt is its argument, not its input (R79).
stdin=$in/stdin
if [ "$kind" = agy ]; then
  cli[agy_at]=$(cat -- "$in/stdin"; printf x)
  cli[agy_at]=${cli[agy_at]%x}
  stdin=/dev/null
fi
# The CLI writes into two pipes, as it always did, and never into the link: what it writes goes into the
# files of R95, and a separate small process copies them to the link as they grow. A link that stalls or
# breaks ends that copy alone. The pipes lie under the random name of this run, never under the nonce.
mkfifo -m 0600 -- "$run/stdout" "$run/stderr" || bad "stream"
rm -f -- "$stream" "$cli_err" "$ended"
(umask 077; set -C; : > "$stream" && : > "$cli_err") 2>/dev/null || bad "stream"
copy='import os, sys, time
side = os.getppid()
files = [(os.open(sys.argv[1], os.O_RDONLY), 1), (os.open(sys.argv[2], os.O_RDONLY), 2)]
try:
    while os.getppid() == side:
        last = os.path.exists(sys.argv[3])
        moved = False
        for fd, to in files:
            part = os.read(fd, 65536)
            while part:
                part = part[os.write(to, part):]
                moved = True
        if not moved:
            if last:
                sys.exit(0)
            time.sleep(0.1)
except OSError:
    pass
sys.exit(1)
'
cat < "$run/stdout" > "$stream" 2>/dev/null 9>&- &
record_pids+=("$!")
cat < "$run/stderr" > "$cli_err" 2>/dev/null 9>&- &
record_pids+=("$!")
streaming=1
"$python" -I -c "$copy" "$stream" "$cli_err" "$tmp/written" </dev/null 9>&- &
copy_pid=$!
# A link that ends sends no signal here: the fetch of the patch ends the CLI by `timeout`'s number and start
# time (the 22nd field of its `stat`), which the exec keeps (run.md R88).
cat -- "$stdin" 9>&- | { read -r -a st < "/proc/$BASHPID/stat" && printf '%s %s\n' "$BASHPID" "${st[21]}" > "$tmp/cli"
exec timeout -k 10 "$left" nice -n 10 bwrap "${ns[@]}" "${view[@]}" \
  "$treebind" "$tree" "$cwd" --ro-bind "$repo" "$cwd/.git" \
  ${readonly_binds[@]+"${readonly_binds[@]}"} \
  --bind "$run/scratch" "$scratch" ${cargo_binds[@]+"${cargo_binds[@]}"} ${bun_binds[@]+"${bun_binds[@]}"} \
  --bind "$home" "$home" ${credentials[@]+"${credentials[@]}"} \
  --ro-bind "$run/sock" /ap-egress --ro-bind "$run/bin" /ap-bin \
  --remount-ro / "${setenv[@]}" --chdir "$cwd" -- \
  bash -c "$inner" ap-inner "$prog" /ap-egress/ap-egress.sock "$port" "${cli[@]}" 9>&-; } > "$run/stdout" 2> "$run/stderr" &
cli_wait_pid=$!
wait "$cli_wait_pid"
rc=$?
cli_wait_pid=
rm -f -- "$tmp/cli"
touch -- "$work/used/$key"
# Nothing writes into the pipes any more, so both files are whole once their writers have ended.
wait "${record_pids[@]}"
record_pids=()
: > "$tmp/written"

# An author's work comes back as one patch (specs/ap/run.md R84), whatever ended the CLI (R88), as
# <work>/egress/<nonce>.patch (mode 0600), which the caller's fetch reads under the key's lock and
# leaves for the 30-day sweep.
save_patch
# The exit, after the stream and the patch and synced like them: where this file is, both are complete (R95).
if (umask 077; printf '%s %s\n' "$rc" "$(wc -c < "$stream")" > "$tmp/exit") && sync -- "$stream" "$tmp/exit"; then
  mv -T -- "$tmp/exit" "$ended" && sync -- "$work/egress"
fi 2>/dev/null
# The copy to the link gets 5 more seconds; a link that took not all of it gets no line that says it did.
for _ in $(seq 1 50); do pid_alive "$copy_pid" || break; sleep 0.1; done
if pid_alive "$copy_pid"; then kill -KILL "$copy_pid" 2>/dev/null; signalled=1; fi
wait "$copy_pid" 2>/dev/null || signalled=1
copy_pid=
exit "$rc"
