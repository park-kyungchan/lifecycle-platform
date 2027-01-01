//! A look on the PC (`specs/ap/run.md` R57 to R63): the placement by one ping and one probe, the
//! launch through `tailscale ssh` of the fixed script `check/stage.sh` with one payload, and the
//! fetch of the proxy's lines; for an author, the fetch of its one patch and its apply to `cwd` (R84), and
//! the fetch of a patch that an earlier launch still owes (R88).
//! Everything that reaches the PC is that script, its arguments, the
//! probe's and the fetch's texts and the payload; every `tailscale` child gets `PATH`, `HOME`, `USER`
//! and `LOGNAME` alone.
use super::{Request, Runtime, egress::pc as proxy, record_path};
use crate::check::{self, Ctx, Pc, Stage, Stages, quote};
use crate::host::{System, digest, new_session_id};
use serde_json::{Value, json};
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::{
    fs::{self, File},
    io::Write,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, UNIX_EPOCH},
};

/// The PC's side of a look, run as `bash -c` (R59, R60).
const SCRIPT: &str = include_str!("../check/stage.sh");
/// The probe (R58): the stage account's login environment, then the CPU count, the one-minute load and
/// `MemAvailable` in kB; whether `PATH` finds the stage's CLI (the fifth argument: `claude`, `agy` or
/// `codex`), `bwrap` and a C compiler, the last `yes` only where the compiler and the file it
/// resolves to are regular files in a directory the look's view shows (the system's directories and
/// the toolchain of `check.md` R8); what the proxy's `check` answers (its text is the second
/// argument, sent within the command: nothing is installed); the CLI's sign-in directory (Claude's
/// configuration directory, Codex's `CODEX_HOME` or `$HOME/.codex`, `agy`'s
/// `$HOME/.gemini/antigravity-cli`); the end of the access token, which the third argument (a
/// `python3 -I` program) reads as one number or `-`: Claude's `<directory>/.credentials.json`, the
/// `exp` of Codex's `<directory>/auth.json` token, nothing for `agy`. When Claude's end is a number
/// within now plus the fourth argument (the look's seconds), it first renews the sign-in by one call
/// of the account's own CLI that renews it (R85: `claude --print --model haiku` of one word, in a
/// scratch directory under the configuration directory that goes with the session it saved there,
/// bounded to 30 s, its output and exit discarded), and reads the end again; it prints the last
/// reading. No other CLI is called. Then
/// `stages <n>` (R77): the sixth argument, a `python3 -I` program, counts under `timeout 5` the
/// key locks held in the directory `locks` beside the first argument's `repos`; it takes and
/// writes nothing that outlasts it. Then the `HEAD` file of the key's repository, read as text. It
/// runs no Windows program and writes nothing but what `check` makes and what the account's Claude CLI
/// writes under its configuration directory.
const PROBE: &str = r#"if [ -r "$HOME/.profile" ]; then . "$HOME/.profile" >/dev/null 2>&1 </dev/null; fi
cli=$5
case $cli in
  codex) cfg=${CODEX_HOME:-$HOME/.codex}; file=$cfg/auth.json ;;
  agy) cfg=$HOME/.gemini/antigravity-cli; file= ;;
  *) cli=claude; cfg=${CLAUDE_CONFIG_DIR:-$HOME/.claude}; file=$cfg/.credentials.json ;;
esac
shown() { case $1 in /usr/* | /bin/* | /sbin/* | /lib/* | /lib32/* | /lib64/* | /libx32/* | "${RUSTUP_HOME:-$HOME/.rustup}"/* | "${CARGO_HOME:-$HOME/.cargo}/bin"/*) return 0 ;; esac; return 1; }
found() {
  local p r
  p=$(command -v "$1" 2>/dev/null) || { echo no; return; }
  if [ "$1" = cc ]; then
    case $p in /*) ;; *) echo no; return ;; esac
    r=$(readlink -f -- "$p" 2>/dev/null) || r=
    if [ -f "$p" ] && [ -n "$r" ] && shown "$p" && shown "$r"; then echo yes; else echo no; fi
    return
  fi
  echo yes
}
end() { [ -n "$file" ] || { echo -; return; }; timeout 10 python3 -I -c "$1" "$cli" "$file" </dev/null 2>/dev/null | head -n 1; }
printf '%s %s %s\n' "$(nproc)" "$(cut -d ' ' -f 1 /proc/loadavg)" "$(sed -n 's/^MemAvailable: *\([0-9][0-9]*\) kB$/\1/p' /proc/meminfo 2>/dev/null)"
printf 'programs %s %s %s\n' "$(found "$cli")" "$(found bwrap)" "$(found cc)"
printf 'egress %s\n' "$(timeout 30 python3 -I -c "$2" check </dev/null 2>/dev/null | head -n 1)"
printf 'config %s\n' "$cfg"
e=$(end "$3")
case $4 in '' | *[!0-9]*) ;; *)
  case $e in '' | *[!0-9]*) ;; *)
    if [ "$cli" = claude ] && command -v claude >/dev/null 2>&1 && [ "$e" -le $(( ( $(date +%s) + 10#$4 ) * 1000 )) ] 2>/dev/null; then
      # The renewal (run.md R85). Not `claude auth status` alone: the installed CLI's `auth status`
      # leaves a token past its end as it was, while one print call renews it. One word to the
      # smallest model, in a scratch directory under the configuration directory (removed with the
      # session the CLI saved for it there), bounded, its output discarded.
      if d=$(mktemp -d "$cfg/ap-renew.XXXXXXXX" 2>/dev/null); then
        ( cd -- "$d" && CLAUDE_CONFIG_DIR="$cfg" timeout 30 claude --print --model haiku --strict-mcp-config --disable-slash-commands ok </dev/null >/dev/null 2>&1 )
        rm -rf -- "$d" "$cfg/projects/$(printf '%s' "$d" | tr -c 'A-Za-z0-9' '-')" 2>/dev/null
      fi
      e=$(end "$3")
    fi ;;
  esac ;;
esac
printf 'expires %s\n' "$e"
st=$(timeout 5 python3 -I -c "$6" "$1" </dev/null 2>/dev/null | head -n 1)
st_n= st_r=
if [ -n "$st" ]; then read -r st_n st_r <<EOF
$st
EOF
fi
printf 'stages %s\n' "$st_n"
printf 'stages_review %s\n' "$st_r"
printf 'head '
[ -L "$1/HEAD" ] || head -c 80 -- "$1/HEAD" 2>/dev/null
printf '\n'
exit 0"#;
/// The program that reads the access token's end, as one number of milliseconds since the epoch or `-`
/// and nothing else of the file: for `claude` the number `claudeAiOauth.expiresAt` of its
/// `.credentials.json`; for `codex` the `exp` (seconds) of the payload of the JWT `tokens.access_token`
/// of its `auth.json`, times 1000, with no call that renews it.
const EXPIRES: &str = r#"import base64, json, math, re, sys
def number(v):
    return v if isinstance(v, (int, float)) and not isinstance(v, bool) and math.isfinite(v) else None
try:
    if sys.argv[1] == "codex":
        parts = json.load(open(sys.argv[2]))["tokens"]["access_token"].split(".")
        if len(parts) != 3 or not all(re.fullmatch(r"[A-Za-z0-9_-]+", p) and len(p) % 4 != 1 for p in parts):
            raise ValueError
        def piece(p):
            return json.loads(base64.b64decode(p.replace("-", "+").replace("_", "/") + "=" * (-len(p) % 4), validate=True))
        head, body = piece(parts[0]), piece(parts[1])
        if not isinstance(head, dict) or not isinstance(body, dict):
            raise ValueError
        v = body["exp"]
        print(v * 1000 if isinstance(v, int) and not isinstance(v, bool) else "-")
    else:
        v = number(json.load(open(sys.argv[2]))["claudeAiOauth"]["expiresAt"])
        print(int(v) if v is not None else "-")
except Exception:
    print("-")
"#;
/// The program that counts the stages in flight on the PC (R77): the regular files, not links, directly
/// in the directory `locks` beside `repos` of its argument (the key's repository), whose name is 16
/// characters of `0-9a-f` and on which a shared `flock` attempt that does not wait fails, and how many
/// of those are light (`reviewer`, `verifier` or `writer`, or an author, `implementer` or `fixer` (R89),
/// recorded beside the lock as `<pid> <role>` with a live PID and not currently holding an active
/// `build-slot.<n>`). A lock it gets is released at
/// once; a file it cannot open is counted as heavy (unknown role); a vanished one is not. It prints
/// `0 0` where `locks` is absent and nothing where `locks` cannot be listed (not a directory, a link,
/// unreadable), so that the probe is then unreadable (`pc_unreachable`) on purpose.
const STAGES: &str = r#"import errno, fcntl, os, re, stat, sys
d = os.path.join(os.path.dirname(os.path.dirname(sys.argv[1])), "locks")
try:
    m = os.lstat(d)
except FileNotFoundError:
    print("0 0"); sys.exit(0)
if not stat.S_ISDIR(m.st_mode): sys.exit(1)
building = set()
for name in os.listdir(d):
    if not re.fullmatch(r"build-slot\.[0-9]+", name): continue
    p = os.path.join(d, name)
    try:
        if not stat.S_ISREG(os.lstat(p).st_mode): continue
        fd = os.open(p, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except OSError: continue
    try:
        try: fcntl.flock(fd, fcntl.LOCK_SH | fcntl.LOCK_NB); fcntl.flock(fd, fcntl.LOCK_UN)
        except OSError:
            k = os.read(fd, 64).decode("ascii", "ignore").strip()
            if re.fullmatch(r"[0-9a-f]{16}", k): building.add(k)
    finally: os.close(fd)
def is_light(key):
    if key in building: return False
    try: rfd = os.open(os.path.join(d, key + ".role"), os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except OSError: return False
    try:
        if not stat.S_ISREG(os.fstat(rfd).st_mode): return False
        parts = os.read(rfd, 64).decode("ascii", "ignore").strip().split()
        if len(parts) != 2 or not parts[0].isdigit() or int(parts[0]) <= 0 or parts[1] not in ("reviewer", "verifier", "writer", "implementer", "fixer"): return False
        try: os.kill(int(parts[0]), 0)
        except ProcessLookupError: return False
        except PermissionError: return True
        return True
    except OSError: return False
    finally: os.close(rfd)
n, r = 0, 0
for name in os.listdir(d):
    if not re.fullmatch(r"[0-9a-f]{16}", name): continue
    p = os.path.join(d, name)
    try:
        if not stat.S_ISREG(os.lstat(p).st_mode): continue
        fd = os.open(p, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError: continue
    except OSError as e:
        if e.errno != errno.ELOOP: n += 1
        continue
    try: fcntl.flock(fd, fcntl.LOCK_SH | fcntl.LOCK_NB); fcntl.flock(fd, fcntl.LOCK_UN)
    except OSError:
        n += 1
        if is_light(name): r += 1
    finally: os.close(fd)
print(f"{n} {r}")
"#;
/// The fetch (R60): waits for the key's lock, which the PC's side holds to its end, and once it holds
/// it prints the lines file of the launch and removes it; without the lock in time it prints nothing,
/// leaves the file and fails.
const FETCH: &str = r#"work=$1 key=$2 nonce=$3
case $key in ????????????????) ;; *) exit 2 ;; esac
case $key in *[!0-9a-f]*) exit 2 ;; esac
case $nonce in '' | *[!0-9a-f-]*) exit 2 ;; esac
case $work in /*) ;; *) exit 2 ;; esac
mkdir -p -- "$work/locks" || exit 1
exec 9>"$work/locks/$key" || exit 1
flock -w 25 9 || exit 1
f=$work/egress/$nonce.lines
if [ -f "$f" ] && [ ! -L "$f" ]; then cat -- "$f" && rm -f -- "$f" || exit 1; fi
exit 0"#;
/// The maker of an author's patch (R84, R88): the PC's side reads it from the payload, the fetch of
/// the patch holds it in its own text.
const MAKE_PATCH: &str = include_str!("../check/patch.sh");
/// The fetch of an author's patch (R84, R88), after the launch has ended here, `MAKE_PATCH` before
/// it. A link that ends sends the PC's side no signal, so it first ends the process that bounds the
/// CLI there, when the one the launch named (its number and its start time) still runs. Then it waits
/// for the key's lock, as the fetch of the lines does; when the lock cannot be taken in time it
/// prints `busy` and exits 0. Once it holds the lock it makes the patch (bounded to 30 s) only when
/// there is none and the tree that stands is this launch's, or when the patch is empty and the PC's
/// boot id differs from the one recorded in `<key>.tree`; a non-empty patch was synced before its
/// rename and is sent as it is, whatever the boot id, while an empty patch under the same boot id
/// means unchanged. When the patch is made under a different boot id, `<nonce>.patch.restarted` is
/// written and synced before `make_patch` runs (answering `busy` with no patch so this key's debt
/// stays and `collect` goes on with the other debts if the mark cannot be written or synced), and
/// the answer says `after_restart` only when that
/// mark stands. A timeout (124 or 137) the first time writes `<nonce>.slow` beside the patch and
/// prints `slow`; a second timeout, any other failure to make the patch while `<key>.tree` still
/// names the launch, or a patch over the size bound while `<key>.tree` still names the launch
/// renames the tree under the key's lock to `<work>/kept/<key>.<nonce>`, touches it, moves any
/// non-empty patch beside it to `<work>/kept/<key>.<nonce>.patch` (and touches it), removes the
/// marks (and any empty patch) and removes `<key>.tree` last, then prints `kept <path>`. If
/// `<work>/kept/<key>.<nonce>` already stands as a real directory (not a symbolic link), the fetch
/// answers `kept <path>` again, also when `<key>.tree` is gone (finishing the move and cleanup
/// first if `<key>.tree` still names this launch and the tree is gone). Otherwise it prints
/// `patch <bytes>[ after_restart]` and the patch (removing `<key>.tree` when it names this launch
/// and leaving the patch and its `.restarted` mark for the 30-day sweep), `too_large <bytes>`
/// without it when over the bound and no tree names this launch, or `none` where neither a patch,
/// a kept directory nor the tree is there.
const PATCH_FETCH: &str = r#"work=$1 key=$2 nonce=$3 max=$4
case $key in ????????????????) ;; *) exit 2 ;; esac
case $key in *[!0-9a-f]*) exit 2 ;; esac
case $nonce in '' | *[!0-9a-f-]*) exit 2 ;; esac
case $max in '' | *[!0-9]*) exit 2 ;; esac
case $work in /*) ;; *) exit 2 ;; esac
pid= began=
running() { local st; read -r -a st 2>/dev/null < "/proc/$pid/stat" && [ "${st[21]-}" = "$began" ]; }
c=$work/tmp/$nonce/cli
if [ -f "$c" ] && [ ! -L "$c" ] && read -r pid began < "$c"; then
  case $pid:$began in :* | *: | *[!0-9:]*) ;; *)
    if running && kill -TERM "$pid" 2>/dev/null; then
      for _ in {1..110}; do running || break; sleep 0.1; done
    fi ;;
  esac
fi
mkdir -p -- "$work/locks" || exit 1
exec 9>"$work/locks/$key" || exit 1
flock -w 25 9 || { echo busy; exit 0; }
f=$work/egress/$nonce.patch t=$work/locks/$key.tree slow=$work/egress/$nonce.slow
kept=$work/kept/$key.$nonce
of= head= old_boot= tree_ours=0
if [ -f "$t" ] && [ ! -L "$t" ] && read -r of head old_boot < "$t" && [ "$of" = "$nonce" ]; then
  tree_ours=1
fi
if [ -d "$kept" ] && [ ! -L "$kept" ]; then
  if [ "$tree_ours" -eq 1 ]; then
    if [ -e "$work/trees/$key" ] || [ -L "$work/trees/$key" ]; then exit 1; fi
    touch -- "$kept" || true
    if [ -f "$f" ] && [ ! -L "$f" ]; then
      if [ -s "$f" ]; then
        if [ ! -e "$kept.patch" ] && [ ! -L "$kept.patch" ]; then
          mv -- "$f" "$kept.patch" || exit 1
          touch -- "$kept.patch" || true
          sync -- "$work/kept" 2>/dev/null || true
        fi
      else
        rm -f -- "$f"
      fi
    fi
    rm -f -- "$f.restarted" "$slow"
    rm -f -- "$t"
  fi
  printf 'kept %s\n' "$kept"
  exit 0
fi
case $old_boot in '' | *[!0-9a-fA-F-]*) old_boot= ;; esac
cur_boot=
read -r cur_boot 2>/dev/null < /proc/sys/kernel/random/boot_id || cur_boot=
case $cur_boot in '' | *[!0-9a-fA-F-]*) cur_boot= ;; esac
boot_diff=0
if [ "$tree_ours" -eq 1 ] && [ -n "$old_boot" ] && [ -n "$cur_boot" ] && [ "$old_boot" != "$cur_boot" ]; then
  boot_diff=1
fi
keep_tree() {
  if [ -d "$work/trees/$key" ] && [ ! -L "$work/trees/$key" ] && [ ! -e "$kept" ] && [ ! -L "$kept" ]; then
    mkdir -p -m 0700 -- "$work/kept" && [ -d "$work/kept" ] && [ ! -L "$work/kept" ] || return 1
    mv -T -- "$work/trees/$key" "$kept" || return 1
    touch -- "$kept" || true
  elif [ -d "$kept" ] && [ ! -L "$kept" ]; then
    if [ -e "$work/trees/$key" ] || [ -L "$work/trees/$key" ]; then return 1; fi
    touch -- "$kept" || true
  elif [ ! -e "$work/trees/$key" ] && [ ! -L "$work/trees/$key" ]; then
    if [ -f "$f" ] && [ ! -L "$f" ] && [ ! -s "$f" ]; then rm -f -- "$f"; fi
    rm -f -- "$f.restarted" "$slow"
    rm -f -- "$t"
    printf '%s\n' "$*"
    return 0
  else
    return 1
  fi
  if [ -f "$f" ] && [ ! -L "$f" ]; then
    if [ -s "$f" ]; then
      if [ ! -e "$kept.patch" ] && [ ! -L "$kept.patch" ]; then
        mv -- "$f" "$kept.patch" || return 1
        touch -- "$kept.patch" || true
        sync -- "$work/kept" 2>/dev/null || true
      fi
    else
      rm -f -- "$f"
    fi
  fi
  rm -f -- "$f.restarted" "$slow"
  rm -f -- "$t"
  printf 'kept %s\n' "$kept"
}
need_make=0
if [ "$tree_ours" -eq 1 ]; then
  if [ ! -e "$f" ] && [ ! -L "$f" ]; then
    need_make=1
  elif [ -f "$f" ] && [ ! -L "$f" ] && [ ! -s "$f" ] && [ "$boot_diff" -eq 1 ]; then
    need_make=1
  fi
fi
if [ "$need_make" -eq 1 ]; then
  case $head in '' | *[!0-9a-f]*) keep_tree none || exit 1; exit 0 ;; esac
  if [ "$boot_diff" -eq 1 ]; then
    [ ! -L "$f.restarted" ] && (umask 077; printf '1\n' > "$f.restarted" && sync -- "$f.restarted") 2>/dev/null || { echo busy; exit 0; }
  else
    rm -f -- "$f.restarted"
  fi
  made=$work/tmp/$nonce.fetch
  mp_def=$(declare -f make_patch)
  mp_rc=0
  if mkdir -p -- "$work/tmp" && rm -rf -- "$made"; then
    timeout -k 5 30 bash -c "$mp_def"'; make_patch "$1" "$2" "$3" "$4" "$5"' \
      ap-make-patch "$work/repos/$key" "$work/trees/$key" "$head" "$made" "$f" 9>&- || mp_rc=$?
  else
    mp_rc=1
  fi
  rm -rf -- "$made"
  if [ "$mp_rc" -ne 0 ]; then
    if [ "$mp_rc" -eq 124 ] || [ "$mp_rc" -eq 137 ]; then
      if [ -f "$slow" ] && [ ! -L "$slow" ]; then
        keep_tree none || exit 1
        exit 0
      fi
      [ ! -L "$slow" ] && (umask 077; printf '1\n' > "$slow") 2>/dev/null || exit 1
      echo slow
      exit 0
    fi
    keep_tree none || exit 1
    exit 0
  fi
  rm -f -- "$slow"
fi
if [ -f "$f" ] && [ ! -L "$f" ]; then
  n=$(wc -c < "$f") || exit 1
  n=${n//[!0-9]/}
  if [ "$n" -gt "$max" ]; then
    if [ "$tree_ours" -eq 1 ]; then
      keep_tree too_large "$n" || exit 1
    else
      printf 'too_large %s\n' "$n"
      rm -f -- "$f.restarted" "$slow"
    fi
  else
    restarted=
    [ -f "$f.restarted" ] && [ ! -L "$f.restarted" ] && restarted=" after_restart"
    printf 'patch %s%s\n' "$n" "$restarted" && cat -- "$f" || exit 1
    if [ "$tree_ours" -eq 1 ]; then rm -f -- "$t"; fi
  fi
elif [ -d "$kept" ] && [ ! -L "$kept" ]; then
  printf 'kept %s\n' "$kept"
else
  rm -f -- "$f.restarted" "$slow"
  if [ "$tree_ours" -eq 1 ]; then rm -f -- "$t"; fi
  echo none
fi
exit 0"#;
/// Bound for `PATCH_FETCH`: above 11 s (CLI TERM wait) + 25 s (`flock -w 25`) + 35 s (`make_patch`
/// `timeout -k 5 30`).
const PATCH_FETCH_MS: u64 = 90_000;
/// Maximum number of 0-byte file paths recorded after a PC restart.
const EMPTY_FILES_MAX: usize = 20;
/// The bound of an author's patch (R84): 8 MiB.
pub(super) const PATCH_MAX: u64 = 8 << 20;
/// Default and maximum wait for an author's place on the PC (R58).
pub(super) const DEFAULT_PLACE_WAIT: u64 = 900;
pub(super) const MAX_PLACE_WAIT: u64 = 3_600;
/// Seconds between probes while an author waits for a place on the PC (R58).
const PLACE_POLL_SECONDS: u64 = 25;
/// The bound of the probe (R58): 30 s for the proxy's `check`, 10 s for each of two readings of the
/// token's end, 30 s for the renewal (R85) and 10 s for the rest, of which the count of stages
/// (R77) takes at most 5. A renewal past its 30 s is ended
/// by its own `timeout` and the probe still answers, so a slow refresh is never `pc_unreachable`.
const PROBE_MS: u64 = 90_000;
/// What a Claude token must have left for a look to run on the PC (R58): the PC's side refreshes it
/// near its end during the look (R59). A Codex token is not renewed: it must end later than this
/// beyond the call's bound (R58).
const SIGN_IN_LEFT_MS: u128 = 300_000;
/// The bound of each page of the read of the holds on host `pc` (R58): one attempt, as `absent`'s.
const HOLDS_MS: u64 = 15_000;
/// The placeholder the PC's side replaces with its proxy socket's path (R59).
const SOCKET: &str = "/ap-egress.sock";
/// The word that stands for an `agy` stage's prompt in the CLI's words on the PC (R79): after
/// `--print`, where the PC's side puts the payload's CLI input.
pub(super) const AGY_PROMPT: &str = "/ap-prompt";

/// Where a look runs: on the PC, with what the probe found, or here, for this reason (R58).
pub(super) enum Place {
    Pc(Box<Placed>),
    Here(&'static str),
}
/// The stage account of a look placed on the PC.
pub(super) struct Placed {
    pub(super) stages: Stages,
    /// `pc-<the user of stages.ssh>`: the `account` of the launch (R63).
    pub(super) account: String,
    /// `<stages.ssh>:<the Claude configuration directory>` (R63).
    pub(super) config: String,
    /// The `HEAD` of the key's repository on the PC, if it has one.
    head: Option<String>,
    /// The key of the look's `cwd` (`check.md` Interface).
    pub(super) key: String,
    /// Build gate limits from `hosts.pc` (R61).
    max_slots: u64,
    cargo_jobs: u64,
    min_available_mb: u64,
    slot_wait_seconds: u64,
    /// Pending-place lock held until the PC shows this stage or its launch ends (R58).
    hold: Mutex<Option<PlaceHold>>,
}
impl Placed {
    /// Releases the local pending-place hold once the PC shows the stage or the launch ends.
    pub(super) fn release_hold(&self) {
        drop(self.hold.lock().unwrap_or_else(|e| e.into_inner()).take());
    }
    #[cfg(test)]
    pub(super) fn test_placed(stages: Stages, key: String, head: Option<String>) -> Placed {
        Placed {
            account: "pc-u".to_owned(),
            config: format!("{}:/pc/.claude", stages.ssh),
            stages,
            head,
            key,
            max_slots: 1,
            cargo_jobs: 1,
            min_available_mb: 0,
            slot_wait_seconds: 1,
            hold: Mutex::new(None),
        }
    }
}
/// One place given on the PC, held by an exclusive `flock` beside `pc-place.lock` (R58).
/// It is removed when dropped and released by the kernel if the calling process is killed.
struct PlaceHold {
    path: PathBuf,
    #[allow(dead_code, reason = "holds the flock until dropped")]
    file: File,
}
impl Drop for PlaceHold {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
static PLACE_SEQ: AtomicU64 = AtomicU64::new(0);

/// The words of a `tailscale` call as the port runs them (R58): `/usr/bin/env -i` with the four
/// variables of this process that a `tailscale` child may have, then `tailscale` and its words.
fn through_env(s: &impl System, words: &[&str]) -> (String, Vec<String>) {
    let mut args = vec!["-i".to_owned()];
    args.extend(environment(s).into_iter().map(|(k, v)| format!("{k}={v}")));
    args.push("tailscale".to_owned());
    args.extend(words.iter().map(|w| (*w).to_owned()));
    ("/usr/bin/env".to_owned(), args)
}
/// `PATH`, `HOME`, `USER` and `LOGNAME` of the port's environment, those that are set (the last of a
/// repeated name wins).
pub(super) fn environment(s: &impl System) -> Vec<(String, String)> {
    let all = s.environment();
    check::TAILSCALE_ENV
        .iter()
        .filter_map(|k| {
            all.iter()
                .rev()
                .find(|(n, _)| n == k)
                .map(|(n, v)| (n.clone(), v.clone()))
        })
        .collect()
}
/// One `tailscale` call through the port: its standard output when it succeeded.
pub(crate) fn call(s: &mut impl System, words: &[&str], ms: u64) -> Option<Vec<u8>> {
    let (program, args) = through_env(s, words);
    let reply = s.call(&program, &args, &Value::Null, ms).ok()?;
    reply.success.then_some(reply.stdout)
}
/// The key of a worktree (`check.md` Interface): the first 16 hexadecimal digits of the SHA-256 of its
/// resolved path.
fn key_of(cwd: &str) -> String {
    let real = fs::canonicalize(cwd)
        .ok()
        .and_then(|p| p.to_str().map(str::to_owned))
        .unwrap_or_else(|| cwd.to_owned());
    digest(real.as_bytes())[..16].to_owned()
}
pub(crate) fn host_of(ssh: &str) -> &str {
    ssh.split_once('@').map_or("", |(_, h)| h)
}
/// Whether the machine of `ssh` answers one `tailscale ping` within 10 seconds (R58).
pub(crate) fn pings(s: &mut impl System, ssh: &str) -> bool {
    let ping = [
        "ping",
        "--c",
        "1",
        "--timeout",
        "10s",
        "--until-direct=false",
        host_of(ssh),
    ];
    call(s, &ping, 12_000).is_some()
}

/// What the probe printed (R58).
struct Found {
    probe: check::Probe,
    programs: bool,
    ready: bool,
    config: String,
    expires: Option<u64>,
    /// The stages in flight on the PC at the probe (R77).
    stages: u64,
    /// How many of `stages` are light (`reviewer`, `verifier` or `writer`) and not building (R77).
    stages_review: u64,
    head: Option<String>,
}
fn parse_count(rest: &str) -> Option<u64> {
    (matches!(rest.len(), 1..=4) && rest.bytes().all(|c| c.is_ascii_digit()))
        .then(|| rest.parse::<u64>().ok())
        .flatten()
}
fn parse(text: &str) -> Option<Found> {
    let mut lines = text.lines();
    let probe = check::probe_line(lines.next()?)?;
    let (mut programs, mut ready, mut config, mut expires, mut stages, mut stages_review, mut head) =
        (None, None, None, None, None, None, None);
    for line in lines {
        if let Some(rest) = line.strip_prefix("programs ") {
            programs = Some(rest == "yes yes yes");
        } else if let Some(rest) = line.strip_prefix("egress ") {
            ready = Some(rest.starts_with("ap-egress ready "));
        } else if let Some(rest) = line.strip_prefix("config ") {
            config = Some(rest.to_owned());
        } else if let Some(rest) = line.strip_prefix("expires ") {
            expires = Some(rest.parse::<u64>().ok());
        } else if let Some(rest) = line.strip_prefix("stages ") {
            stages = Some(parse_count(rest));
        } else if let Some(rest) = line.strip_prefix("stages_review ") {
            stages_review = Some(parse_count(rest));
        } else if let Some(rest) = line.strip_prefix("head ") {
            head = Some(Some(rest.to_owned()).filter(|h| check::is_hex(h)));
        }
    }
    let config = config.filter(|c| c.starts_with('/') && !c.contains('\0'))?;
    let stages = stages??;
    let stages_review = match stages_review {
        Some(v) => v?,
        None => 0,
    };
    if stages_review > stages {
        return None;
    }
    Some(Found {
        probe,
        programs: programs?,
        ready: ready?,
        config,
        expires: expires?,
        stages,
        stages_review,
        head: head?,
    })
}
/// The admission of host `pc` (`specs/ap/run.md` R78, R79): a
/// `reviewer` of runtime `claude`, `agy` or `codex`, whose request is `plain`: `limits` of `scratch`
/// and at most `read_only` files of at most 1 MiB, and no `resume`. An `implementer` or a `fixer` is
/// `author_admitted`'s, which `ap run` alone reads.
pub(crate) fn admitted(runtime: super::Runtime, role: &str, plain: bool) -> bool {
    matches!(
        runtime,
        super::Runtime::Claude | super::Runtime::Agy | super::Runtime::Codex
    ) && role == "reviewer"
        && plain
}
/// The admission of an author on the PC by `ap run` (R84): an `implementer` or a `fixer` of the
/// runtimes and under the conditions `admitted` gives a reviewer.
pub(crate) fn author_admitted(runtime: super::Runtime, role: &str, plain: bool) -> bool {
    author(role) && admitted(runtime, "reviewer", plain)
}
/// Whether a role is an author's, whose work on the PC comes back as one patch (R84).
pub(super) fn author(role: &str) -> bool {
    matches!(role, "implementer" | "fixer")
}
/// Outcome of `place_or_wait` (R58, R63).
pub(super) struct Outcome {
    pub(super) place: Place,
    pub(super) counted: Option<(u64, u64)>,
    pub(super) windows_mb: Option<u64>,
    pub(super) windows_unknown: Option<&'static str>,
    pub(super) waited_seconds: u64,
    pub(super) waited: bool,
}
/// The placement of a look (R58): once per call, after the claim of `out`. Before the ping the
/// active holds are read once: one on host `pc` keeps the look here (`pc_held`), and so does a read
/// that fails (`pc_hold_unread`), with nothing sent to the PC (R82). Nothing of the
/// probe is written to the store (R76). `counted` is the count of stages the probe found and the bound
/// R77 computed from it, once the probe was parsed, whatever was decided (R63); `windows_mb` the fresh
/// Windows free memory reading when `hosts.pc.windows` is configured, and `windows_unknown` why it was
/// unknown otherwise.
pub(super) fn place(s: &mut impl System, q: &Request) -> Outcome {
    let (mut counted, mut windows_mb, mut windows_unknown) = (None, None, None);
    let place = decide(s, q, &mut counted, &mut windows_mb, &mut windows_unknown);
    Outcome {
        place,
        counted,
        windows_mb,
        windows_unknown,
        waited_seconds: 0,
        waited: false,
    }
}
/// The FIFO queue lock serializing waiting authors on this host (R58).
fn place_lock_path(s: &impl System) -> PathBuf {
    Path::new(&proxy::log_path(s)).with_file_name("pc-place.lock")
}
/// File recording the UTC Unix timestamp of the newest author place given on the PC (R58).
fn author_placed_path(s: &impl System) -> PathBuf {
    Path::new(&proxy::log_path(s)).with_file_name("pc-author-placed")
}
/// Reads the timestamp of the newest author place given on the PC, if present, valid, and not
/// more than 60 seconds in the future.
fn last_author_placed(s: &impl System, now_secs: f64) -> Option<f64> {
    let bytes = fs::read(author_placed_path(s)).ok()?;
    std::str::from_utf8(&bytes)
        .ok()?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0 && *v <= now_secs + 60.0)
}
/// Atomically records the UTC Unix timestamp when this host gives an author a place on the PC.
fn record_author_placed(s: &impl System, at_secs: f64) {
    use std::os::unix::fs::OpenOptionsExt;
    let path = author_placed_path(s);
    if let Some(parent) = path.parent()
        && let Err(e) = fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
    {
        eprintln!(
            "ap run: {}: {e}; author place time not recorded",
            path.display()
        );
        return;
    }
    let nanos = s
        .wall()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tmp = path.with_file_name(format!(
        ".tmp.pc-author-placed.{}-{nanos}-{}",
        std::process::id(),
        PLACE_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| {
            f.write_all(format!("{at_secs:.6}\n").as_bytes())?;
            fs::rename(&tmp, &path)
        });
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        eprintln!(
            "ap run: {}: {e}; author place time not recorded",
            path.display()
        );
    }
}
/// Directory holding one `flock`-ed file per place given and not yet shown on the PC (R58).
fn places_dir(s: &impl System) -> PathBuf {
    Path::new(&proxy::log_path(s)).with_file_name("pc-places")
}
/// Reserves a place file under `pc-places` beside `pc-place.lock`: written and exclusively
/// locked on a hidden `.tmp.*` path, then renamed into place so scanners never observe an unlocked
/// creation. Returns `None` if the directory or file cannot be created.
fn reserve_place(s: &impl System, role: &str) -> Option<PlaceHold> {
    use rustix::fs::{FlockOperation, flock};
    use std::os::unix::fs::OpenOptionsExt;
    let dir = places_dir(s);
    if let Err(e) = fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
    {
        eprintln!("ap run: {}: {e}; place hold not recorded", dir.display());
        return None;
    }
    let nanos = s
        .wall()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let name = format!(
        "{}-{nanos}-{}",
        std::process::id(),
        PLACE_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let tmp = dir.join(format!(".tmp.{name}"));
    let path = dir.join(&name);
    let made = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut file| {
            flock(&file, FlockOperation::NonBlockingLockExclusive)?;
            file.write_all(format!("{role}\n").as_bytes())?;
            fs::rename(&tmp, &path)?;
            Ok(file)
        });
    match made {
        Ok(file) => Some(PlaceHold { path, file }),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            eprintln!("ap run: {}: {e}; place hold not recorded", path.display());
            None
        }
    }
}
/// Counts live pending places held under `pc-places` as `(total, light)`, removing any orphaned
/// file whose holder exited or was killed. Unknown or unreadable entries count as heavy.
/// Only an absent directory counts as `(0, 0)`; any other read error returns `None` so no stage
/// is admitted past a place that may be given.
/// With `clean` a file without a live holder is removed; `ap status pc` only reads.
fn pending_places(s: &impl System, clean: bool) -> Option<(u64, u64)> {
    use rustix::fs::{FlockOperation, Mode, OFlags, flock, open};
    use std::io::Read;
    let dir = places_dir(s);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some((0, 0)),
        Err(e) => {
            eprintln!("ap run: {}: {e}; pending places unreadable", dir.display());
            return None;
        }
    };
    let (mut total, mut light) = (0u64, 0u64);
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                eprintln!("ap run: {}: {e}; pending places unreadable", dir.display());
                return None;
            }
        };
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() => {}
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                total = total.saturating_add(1);
                continue;
            }
        }
        let fd = match open(
            &path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT | rustix::io::Errno::LOOP) => continue,
            Err(_) => {
                total = total.saturating_add(1);
                continue;
            }
        };
        let mut file = File::from(fd);
        match flock(&file, FlockOperation::NonBlockingLockShared) {
            Ok(()) => {
                // No live holder: clean up if we can take exclusive lock, never count it.
                if clean && flock(&file, FlockOperation::NonBlockingLockExclusive).is_ok() {
                    let _ = fs::remove_file(&path);
                }
            }
            Err(rustix::io::Errno::WOULDBLOCK) => {
                total = total.saturating_add(1);
                let mut buf = [0u8; 64];
                if let Ok(n) = file.read(&mut buf)
                    && std::str::from_utf8(&buf[..n]).is_ok_and(|t| t.trim() == "reviewer")
                {
                    light = light.saturating_add(1);
                }
            }
            Err(_) => {
                total = total.saturating_add(1);
            }
        }
    }
    Some((total, light))
}
/// Takes the exclusive FIFO queue lock `path` within `limit`. Returns `Ok(Some((file, queued)))`
/// where `queued` is true when this call waited behind another holder, or `Ok(None)` on timeout.
fn take_place_lock(path: &Path, limit: Duration) -> std::io::Result<Option<(File, bool)>> {
    use rustix::fs::{FlockOperation, flock};
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::mpsc::{RecvTimeoutError, channel};
    if let Some(parent) = path.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    match flock(&file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => return Ok(Some((file, false))),
        Err(rustix::io::Errno::WOULDBLOCK) => {}
        Err(e) => return Err(e.into()),
    }
    let (sender, receiver) = channel::<std::io::Result<File>>();
    std::thread::spawn(move || {
        let taken = loop {
            match flock(&file, FlockOperation::LockExclusive) {
                Ok(()) => break Ok(file),
                Err(rustix::io::Errno::INTR) => {}
                Err(e) => break Err(e.into()),
            }
        };
        let _ = sender.send(taken);
    });
    match receiver.recv_timeout(limit) {
        Ok(taken) => taken.map(|f| Some((f, true))),
        Err(RecvTimeoutError::Timeout) => Ok(None),
        Err(RecvTimeoutError::Disconnected) => Err(std::io::Error::other(
            "the place queue lock request ended without an answer",
        )),
    }
}
/// Places a stage on the PC, waiting for an author refused `pc_busy` or `pc_memory_low` up to
/// `q.place_wait_seconds` in FIFO arrival order (R58).
pub(super) fn place_or_wait(s: &mut impl System, q: &Request) -> Outcome {
    if !author(&q.role) || q.place_wait_seconds == 0 {
        return place(s, q);
    }
    let started = s.now();
    let limit = Duration::from_secs(q.place_wait_seconds);
    let mut paused = Duration::ZERO;
    let mut waited = false;
    let lock_path = place_lock_path(s);
    let lock = match take_place_lock(&lock_path, limit) {
        Ok(Some((file, queued))) => {
            waited |= queued;
            Some(file)
        }
        Ok(None) => {
            let secs = s
                .now()
                .saturating_duration_since(started)
                .max(paused)
                .as_secs()
                .min(q.place_wait_seconds);
            return Outcome {
                place: Place::Here("pc_busy"),
                counted: None,
                windows_mb: None,
                windows_unknown: None,
                waited_seconds: secs,
                waited: true,
            };
        }
        Err(e) => {
            eprintln!(
                "ap run: {}: {e}; probing pc without waiting",
                lock_path.display()
            );
            return place(s, q);
        }
    };
    loop {
        let mut out = place(s, q);
        if !matches!(out.place, Place::Here("pc_busy" | "pc_memory_low")) {
            let secs = if waited {
                s.now()
                    .saturating_duration_since(started)
                    .max(paused)
                    .as_secs()
            } else {
                0
            };
            drop(lock);
            out.waited_seconds = secs;
            out.waited = waited;
            return out;
        }
        let used = s.now().saturating_duration_since(started).max(paused);
        if used >= limit {
            let secs = if waited { used.as_secs() } else { 0 };
            drop(lock);
            out.waited_seconds = secs;
            out.waited = waited;
            return out;
        }
        waited = true;
        let step = (limit - used).min(Duration::from_secs(PLACE_POLL_SECONDS));
        s.pause(step);
        paused = paused.saturating_add(step);
    }
}
/// The memory charge a new stage needs on the PC (R77): an author keeps `min_available_mb`, a
/// reviewer keeps `review_min_available_mb`.
fn stage_min_mb(pc: &Pc, role: &str) -> u64 {
    if author(role) {
        pc.min_available_mb
    } else {
        pc.review_min_available_mb
    }
}
/// The bound on the PC's stages in flight (R77) from the probe's `reading`, `hosts.pc`, the new
/// stage's `role`, and the stages already in flight (`total`, of which `review` are non-building
/// reviewers/writers and the rest heavy/unknown), with whether the memory term is the one below the
/// busy term (`pc_memory_low`).
/// From whole numbers only: T = `busy_load` x CPUs x 100 rounded; L = (T - `load_x100`) / 100
/// rounded down, but never under half of T / 100 (R90: a stage mostly waits for its model); when `new_mb` (`stage_min_mb`) is 0 there is no
/// memory term; otherwise heavy stages in flight are charged `min_available_mb`, light stages
/// `review_min_available_mb`, and M is the total count of stages that fits in `available_mb` so
/// `total < M` holds if and only if `heavy * min_available_mb + review * review_min_available_mb +
/// new_mb <= available_mb`.
fn bound_of(reading: &check::Reading, pc: &Pc, role: &str, total: u64, review: u64) -> (u64, bool) {
    let t = (pc.busy_load * reading.cpus as f64 * 100.0).round() as i128;
    let load = (t - i128::from(reading.load_x100)).max(t / 2).max(0) as u64 / 100;
    let load = match pc.max_authors {
        Some(most) if author(role) => load.min(most),
        _ => load,
    };
    let new_mb = stage_min_mb(pc, role);
    if new_mb == 0 {
        return (load, false);
    }
    let heavy = total.saturating_sub(review);
    let heavy_mb = heavy.saturating_mul(pc.min_available_mb);
    let in_flight_mb = heavy_mb.saturating_add(review.saturating_mul(pc.review_min_available_mb));
    let memory = if in_flight_mb <= reading.available_mb {
        total.saturating_add((reading.available_mb - in_flight_mb) / new_mb)
    } else if heavy_mb > reading.available_mb {
        reading.available_mb / pc.min_available_mb
    } else {
        heavy.saturating_add((reading.available_mb - heavy_mb) / pc.review_min_available_mb)
    };
    (load.min(memory), memory < load)
}
/// The filter of the one search of `held`: the active holds, as `ap status` reads them.
fn active() -> Value {
    json!({"all": [{"eq": ["status", "active"]}]})
}
/// Whether an active hold names host `pc` as its subject (R58, R82): one search of the active holds of
/// `store` (the host's own without one), each page one attempt bound to 15 seconds as the store's
/// other reads of `ap run` (`absent`, `start_run`), a hold of any other subject read and passed over.
/// None when the search failed or an answer could not be read.
fn held(s: &mut impl System, store: Option<&str>) -> Option<bool> {
    let filter = Some(active());
    let (holds, _) = crate::store::search_pages(
        s,
        store,
        ("hold", filter),
        crate::store::STATUS_PAGE,
        HOLDS_MS,
    )
    .ok()?;
    Some(holds.iter().any(|(_, h)| holds_pc(h)))
}
/// Whether a hold is active and names host `pc` as its subject (R58).
pub(crate) fn holds_pc(h: &Value) -> bool {
    h["status"] == "active"
        && h["subject"]["object_type"] == "host"
        && h["subject"]["native_key"] == "pc"
}
/// The words that `tailscale ssh` runs on the PC for the probe of R58.
fn probe_words(stages: &Stages, key: &str, timeout: u64, runtime: Runtime) -> String {
    format!(
        "bash -c {} ap-stage-probe {} {} {} {} {} {}",
        quote(PROBE),
        quote(&format!("{}/repos/{key}", stages.work)),
        quote(proxy::PROGRAM),
        quote(EXPIRES),
        quote(&timeout.to_string()),
        quote(runtime.word()),
        quote(STAGES)
    )
}
/// A stage that asks for a place: its role, its runtime and its time in seconds.
struct Asking<'a> {
    role: &'a str,
    runtime: Runtime,
    timeout: u64,
}
/// What this host knows besides the probe: the places given and not yet shown on the PC (all, and the light ones),
/// Windows' fresh reading, when the newest author got a place, and the clock.
struct Beside {
    pending: (u64, u64),
    windows: Option<check::WindowsMemory>,
    last_author: Option<f64>,
    wall: Duration,
}
/// What the probe and the readings beside it decide for one stage (R58, R77): the count of stages and the bound, and
/// why the PC does not take it, None when it does. `ap run` places by it and `ap status pc` reports by it.
fn judge(
    pc: &Pc,
    asking: &Asking<'_>,
    found: &Found,
    beside: &Beside,
) -> ((u64, u64), Option<&'static str>) {
    let role = asking.role;
    let r = check::reading_of(&found.probe, found.probe.wsl_mb);
    let total = found.stages.saturating_add(beside.pending.0);
    let light = found.stages_review.saturating_add(beside.pending.1);
    let (bound, memory) = bound_of(&r, pc, role, total, light);
    let refused = || {
        if !found.programs || !found.ready {
            return Some("pc_not_ready");
        }
        let now = beside.wall.as_millis();
        let later_than = |ms: u128| found.expires.is_some_and(|e| u128::from(e) > now + ms);
        match asking.runtime {
            // Claude's token is refreshed during the look (R59): 300 s left are enough. The end read is
            // the probe's second reading, after its renewal (R85).
            Runtime::Claude if !later_than(SIGN_IN_LEFT_MS) => return Some("pc_signed_out"),
            // Codex's is not renewed: it must outlast the call's bound and 300 s (R58).
            Runtime::Codex if !later_than(u128::from(asking.timeout) * 1000 + SIGN_IN_LEFT_MS) => {
                return Some("pc_not_ready");
            }
            // `agy`'s sign-in is renewed by the PC's side (`run-limits.md` R22): no decision here.
            Runtime::Claude | Runtime::Codex | Runtime::Agy => {}
        }
        if found.probe.available_mb() < stage_min_mb(pc, role) {
            return Some("pc_memory_low");
        }
        // Windows free memory floor applies to authors only, separately from Linux MemAvailable (R58).
        if author(role)
            && let (Some(win), Some(w)) = (&pc.windows, beside.windows)
            && w.free_mb < win.min_free_mb
        {
            return Some("pc_memory_low");
        }
        // R77: the PC's own count of stages in flight plus local pending holds, at or over the bound.
        if total >= bound {
            return Some(if memory { "pc_memory_low" } else { "pc_busy" });
        }
        // One fresh Windows reading starts one author: wait for a reading at least 60 s after the
        // newest author place given on the PC (R58).
        if author(role)
            && pc.windows.is_some()
            && let Some(w) = beside.windows
            && let Some(last_at) = beside.last_author
            && w.at_secs < last_at + 60.0
        {
            return Some("pc_busy");
        }
        None
    };
    ((total, bound), refused())
}
/// What the agents' side of the PC answers `ap status pc` (`specs/ap/status.md` R71).
pub(crate) struct Readiness {
    /// Why it takes no author now, and why no reviewer; None when it takes one.
    pub(crate) author: Option<&'static str>,
    pub(crate) reviewer: Option<&'static str>,
    pub(crate) linux_mb: u64,
}
/// Asks the agents' side within `ms` what `ap run` asks it, for the runtime `agy`: that one reads no sign-in and
/// renews none. Nothing is placed, recorded or removed. None when it gives no answer that can be read.
pub(crate) fn readiness(
    s: &mut impl System,
    pc: &Pc,
    windows: Option<check::WindowsMemory>,
    ms: u64,
) -> Option<Readiness> {
    let stages = pc.stages.as_ref()?;
    let pending = pending_places(s, false);
    let text = probe_words(stages, "none", 0, Runtime::Agy);
    let out = call(s, &["ssh", &stages.ssh, &text], ms)?;
    let found = parse(&String::from_utf8_lossy(&out))?;
    let linux_mb = found.probe.available_mb();
    let Some(pending) = pending else {
        let unread = Some("pc_places_unread");
        return Some(Readiness {
            author: unread,
            reviewer: unread,
            linux_mb,
        });
    };
    let wall = s.wall().duration_since(UNIX_EPOCH).unwrap_or_default();
    let beside = Beside {
        pending,
        windows,
        last_author: last_author_placed(s, wall.as_secs_f64()),
        wall,
    };
    let of = |role: &str| {
        let (runtime, timeout) = (Runtime::Agy, 0);
        let asking = Asking {
            role,
            runtime,
            timeout,
        };
        judge(pc, &asking, &found, &beside).1
    };
    Some(Readiness {
        author: of("implementer"),
        reviewer: of("reviewer"),
        linux_mb,
    })
}
/// The decisions of `place`.
fn decide(
    s: &mut impl System,
    q: &Request,
    counted: &mut Option<(u64, u64)>,
    windows_mb: &mut Option<u64>,
    windows_unknown: &mut Option<&'static str>,
) -> Place {
    let Some(
        pc @ Pc {
            stages: Some(stages),
            ..
        },
    ) = &q.pc
    else {
        return Place::Here("no_pc_in_policy");
    };
    // R58, R82: an active hold on host `pc`, read from the store before the ping, keeps the look
    // here; a read that fails keeps it here too, so the PC is never used against an unread hold.
    match held(s, q.store.as_deref()) {
        Some(false) => {}
        Some(true) => return Place::Here("pc_held"),
        None => return Place::Here("pc_hold_unread"),
    }
    if !pings(s, &stages.ssh) {
        return Place::Here("pc_unreachable");
    }
    let key = key_of(&q.cwd);
    let text = probe_words(stages, &key, q.timeout, q.runtime);
    // Count unshown local places before sending the probe so a stage that takes its lock and
    // removes its place file while the probe is in flight cannot be missed by both (R58, R77).
    let Some(pending) = pending_places(s, true) else {
        return Place::Here("pc_unreachable");
    };
    let Some(out) = call(s, &["ssh", &stages.ssh, &text], PROBE_MS) else {
        return Place::Here("pc_unreachable");
    };
    let Some(found) = parse(&String::from_utf8_lossy(&out)) else {
        return Place::Here("pc_unreachable");
    };
    // One reading of this host's clock for every test of this probe.
    let wall_time = s.wall();
    let wall = wall_time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let win_reading = if pc.windows.is_some() {
        match check::read_windows_memory_status(&s.environment(), wall_time) {
            check::WindowsMemoryRead::Fresh(w) => {
                *windows_mb = Some(w.free_mb);
                *windows_unknown = None;
                Some(w)
            }
            check::WindowsMemoryRead::Unknown(why) => {
                *windows_mb = None;
                *windows_unknown = Some(why);
                None
            }
        }
    } else {
        None
    };
    let beside = Beside {
        pending,
        windows: win_reading,
        last_author: last_author_placed(s, wall.as_secs_f64()),
        wall,
    };
    let asking = Asking {
        role: &q.role,
        runtime: q.runtime,
        timeout: q.timeout,
    };
    let (count, refused) = judge(pc, &asking, &found, &beside);
    *counted = Some(count);
    if let Some(why) = refused {
        return Place::Here(why);
    }
    let hold = Mutex::new(reserve_place(s, &q.role));
    if author(&q.role) {
        record_author_placed(s, wall.as_secs_f64());
    }
    let user = stages.ssh.split_once('@').map_or("", |(u, _)| u);
    Place::Pc(Box::new(Placed {
        account: format!("pc-{user}"),
        config: format!("{}:{}", stages.ssh, found.config),
        head: found.head,
        key,
        stages: stages.clone(),
        max_slots: pc.max_slots,
        cargo_jobs: pc.cargo_jobs,
        min_available_mb: pc.min_available_mb,
        slot_wait_seconds: pc.slot_wait_seconds,
        hold,
    }))
}

/// What a launch on the PC is given besides the CLI's words: the payload on its standard input (a
/// file of this host, removed with the guard) and the words of the call.
pub(super) struct Staged {
    pub(super) input: File,
    pub(super) nonce: String,
    pub(super) words: Vec<String>,
    /// The commit the worktree's state was sent at, which an author's patch applies to (R84).
    pub(super) head: String,
    _stage: Stage,
}
/// A tar of `members` of `dir` into `file`.
fn tar(ctx: &Ctx, dir: &Path, file: &Path, members: &[&str]) -> bool {
    let mut c = ctx.command("tar");
    c.arg("-C")
        .arg(dir)
        .arg("-cf")
        .arg(file)
        .args(members)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    check::status_of(ctx, &mut c)
}
/// The bytes the CLI reads on its standard input: the prompt, with a `lead` before it, or an ask's
/// sentence alone (`input` of `run.rs`, as bytes). An `agy` stage takes its prompt as one argument:
/// the bytes are that argument, which the PC's side puts in place of the placeholder (R79).
fn cli_input(q: &Request, lead: Option<&str>, ask: bool) -> std::io::Result<Vec<u8>> {
    if q.runtime == Runtime::Agy {
        return Ok(q.argument.as_bytes().to_vec());
    }
    let mut bytes = Vec::new();
    if !ask && let Some(note) = &q.front_end_note {
        bytes.extend_from_slice(note.as_bytes());
        bytes.extend_from_slice(b"\n\n");
    }
    if let Some(l) = lead {
        bytes.extend_from_slice(l.as_bytes());
    }
    if !ask {
        bytes.extend(fs::read(&q.prompt)?);
    }
    Ok(bytes)
}
/// The launch on the PC (R59): the payload, a fresh nonce, and the words after `systemd-run … --` up
/// to the CLI's. `cli` are the CLI's words as R11 and R12 build them, `resume` whether it resumes.
/// On failure returns the stage-level cause code (`specs/ap/run.md` R93).
pub(super) fn stage(
    s: &mut impl System,
    q: &Request,
    p: &Placed,
    (lead, ask): (Option<&str>, bool),
    session: &str,
    cli: &[String],
) -> Result<Staged, super::Cause> {
    const EXTRA_DIR: super::Cause = cause!("payload_extra_failed");
    const FRAME: super::Cause = cause!("payload_frame_failed");
    let ctx = Ctx::own();
    let temp = ctx.temp_dir();
    check::sweep_left_stages(&ctx, &temp);
    let nonce = new_session_id(s).map_err(|_| cause!("stage_nonce_failed"))?;
    let limits = &q.limits;
    let dir = temp.join(format!("ap-stage.{nonce}"));
    let guard = check::create_locked_stage(dir.clone()).map_err(|_| cause!("stage_dir_failed"))?;
    let tree = check::worktree(&ctx, &q.cwd).map_err(|f| match f.code {
        "origin_not_github" => cause!("origin_not_github"),
        "not_a_worktree" => cause!("not_a_worktree"),
        _ => cause!("worktree_failed"),
    })?;
    let first =
        check::payload(&ctx, &tree, p.head.as_deref(), &dir).map_err(|step| match step {
            "stage" => cause!("payload_stage_failed"),
            "bundle" => cause!("payload_bundle_failed"),
            "git" => cause!("payload_git_failed"),
            "tar" => cause!("payload_tar_failed"),
            _ => cause!("payload_failed"),
        })?;
    // What `check.md` R7 does not carry: the commit of origin/main and the history the bundle lacks,
    // each read-only file, and the proxy's text.
    let x = dir.join("x");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&x)
        .map_err(|_| EXTRA_DIR)?;
    let git = |words: &[&str]| check::git(&ctx, &tree.dir, words);
    let mut members = vec!["egress.py", "patch.sh", "build-limits"];
    fs::write(x.join("egress.py"), proxy::PROGRAM).map_err(|_| EXTRA_DIR)?;
    fs::write(x.join("patch.sh"), MAKE_PATCH).map_err(|_| EXTRA_DIR)?;
    fs::write(
        x.join("build-limits"),
        format!(
            "max_slots={}\ncargo_jobs={}\nmin_available_mb={}\nslot_wait_seconds={}\n",
            p.max_slots, p.cargo_jobs, p.min_available_mb, p.slot_wait_seconds
        ),
    )
    .map_err(|_| EXTRA_DIR)?;
    let main = git(&[
        "--no-optional-locks",
        "rev-parse",
        "-q",
        "--verify",
        "refs/remotes/origin/main^{commit}",
    ])
    .and_then(check::line)
    .filter(|m| check::is_hex(m));
    if let Some(main) = &main {
        fs::write(x.join("main"), main).map_err(|_| EXTRA_DIR)?;
        members.push("main");
        let known = p
            .head
            .as_deref()
            .filter(|h| {
                git(&[
                    "--no-optional-locks",
                    "cat-file",
                    "-e",
                    &format!("{h}^{{commit}}"),
                ])
                .is_some()
            })
            .map(|h| format!("^{h}"));
        let file = x.join("main.bundle");
        let file_text = file.to_str().ok_or(EXTRA_DIR)?;
        let mut words = vec![
            "--no-optional-locks",
            "bundle",
            "create",
            "-q",
            file_text,
            "refs/remotes/origin/main",
            "^HEAD",
        ];
        words.extend(known.as_deref());
        // Empty when origin/main is already in HEAD's history: then the bundle of HEAD holds it.
        if git(&words).is_some() {
            members.push("main.bundle");
        }
    }
    if !limits.read_only.is_empty() {
        fs::create_dir(x.join("ro")).map_err(|_| EXTRA_DIR)?;
        let mut names = vec![];
        for (i, (path, _)) in limits.read_only.iter().enumerate() {
            fs::copy(path, x.join("ro").join(i.to_string()))
                .map_err(|_| cause!("payload_read_only_failed"))?;
            names.extend_from_slice(path.as_bytes());
            names.push(0);
        }
        fs::write(x.join("ro-paths"), names).map_err(|_| EXTRA_DIR)?;
        members.extend(["ro", "ro-paths"]);
    }
    let second = dir.join("extra.tar");
    if !tar(&ctx, &x, &second, &members) {
        return Err(cause!("payload_extra_tar_failed"));
    }
    // One payload: `tar <bytes>`, the worktree's tar, `extra <bytes>`, the extra tar, the CLI's input.
    let frame = dir.join("frame");
    let mut out = File::create(&frame).map_err(|_| FRAME)?;
    for (name, file) in [("tar", &first), ("extra", &second)] {
        let mut part = File::open(file).map_err(|_| FRAME)?;
        let size = part.metadata().map_err(|_| FRAME)?.len();
        writeln!(out, "{name} {size}").map_err(|_| FRAME)?;
        std::io::copy(&mut part, &mut out).map_err(|_| FRAME)?;
    }
    out.write_all(&cli_input(q, lead, ask).map_err(|_| cause!("payload_prompt_failed"))?)
        .map_err(|_| FRAME)?;
    drop(out);
    let input = File::open(&frame).map_err(|_| FRAME)?;
    // Nothing reopens these paths after `input` holds `frame`'s inode; unlink now so a killed call
    // drops the payload bytes once the last descriptor closes.
    for path in [&first, &second, &frame, &dir.join("names")] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir_all(dir.join("p"));
    let _ = fs::remove_dir_all(&x);
    // The words of the PC's shell: each one quoted, since `tailscale ssh` joins them with spaces.
    let outside = proxy::outside(q.runtime, &q.role, Path::new(SOCKET), &nonce);
    let mut words = vec![
        "bash".to_owned(),
        "-c".to_owned(),
        SCRIPT.to_owned(),
        "ap-stage".to_owned(),
        p.stages.work.clone(),
        p.key.clone(),
        nonce.clone(),
        q.timeout.to_string(),
        q.cwd.clone(),
        limits.scratch.clone(),
        session.to_owned(),
    ];
    words.extend(outside);
    words.push(q.pc_env.len().to_string());
    words.extend(q.pc_env.iter().map(|(k, v)| format!("{k}={v}")));
    words.extend(cli.iter().cloned());
    Ok(Staged {
        input,
        nonce,
        words,
        head: tree.head.clone(),
        _stage: guard,
    })
}
/// The words of a launch on the PC after `systemd-run … --` (R59). In an author's launch `ssh` asks
/// the PC's side every 30 seconds and ends with 255 after six questions without an answer: a link
/// that went silent with words still on their way would otherwise hold the call to its bound.
pub(super) fn launch_words(p: &Placed, staged: &Staged, role: &str) -> Vec<String> {
    let remote: Vec<String> = staged.words.iter().map(|w| quote(w)).collect();
    let mut words: Vec<String> = ["tailscale", "ssh", &p.stages.ssh]
        .map(str::to_owned)
        .into();
    if author(role) {
        words.extend(ALIVE.map(str::to_owned));
    }
    words.push(remote.join(" "));
    words
}
const ALIVE: [&str; 4] = [
    "-o",
    "ServerAliveInterval=30",
    "-o",
    "ServerAliveCountMax=6",
];
/// What the caller is told when `ssh` ended an author's launch with 255 and its patch is not
/// applied (R93): which one, when its stream was last written, and what became of its patch.
pub(super) fn lost_line(
    role: &str,
    exit_code: Option<i32>,
    name: &str,
    last: Option<&str>,
    record: &Value,
) -> Option<String> {
    // A good result with its patch applied is a good end; a good result whose patch did not come is none.
    let well = record["state"] == "ok" && record["patch_reason"].is_null();
    if !author(role) || exit_code != Some(255) || well {
        return None;
    }
    let last = last.map_or("it had said nothing".to_owned(), |t| {
        format!("its last word came at {t}")
    });
    let detail = record["patch_detail"].as_str().unwrap_or("its record");
    let patch = match (record["patch"]["path"].as_str(), record["patch_reason"].as_str()) {
        (Some(path), _) => format!("its patch is kept at {path} and is not applied"),
        (None, Some("pc_patch_waiting")) => "whatever it had changed is still on the PC: the next `ap run` that the PC answers fetches it, names the file and does not apply it".to_owned(),
        (None, Some("pc_patch_kept_on_pc")) => format!("its work stays on the PC: {detail}"),
        (None, Some("launch")) => "it had changed nothing".to_owned(),
        (None, Some(reason)) => format!("no patch of it lies here ({reason})"),
        (None, None) => "the record says what became of its patch".to_owned(),
    };
    Some(format!(
        "ap run: {name}: the link to the PC ended, {last}; {patch}; nothing runs this order again by itself"
    ))
}
/// The fetch of the proxy's lines (R60), after a launch on the PC has ended: the lines it printed
/// that carry the launch's nonce are appended to the egress log. The count, or None where the fetch
/// failed (no answer, or no lock in time), which appends nothing.
pub(super) fn fetch(s: &mut impl System, q: &Request, p: &Placed, nonce: &str) -> Option<usize> {
    let text = format!(
        "bash -c {} ap-stage-fetch {} {} {}",
        quote(FETCH),
        quote(&p.stages.work),
        quote(&p.key),
        quote(nonce)
    );
    let out = call(s, &["ssh", &p.stages.ssh, &text], 30_000)?;
    let dir: PathBuf = Ctx::own().temp_dir().join(format!("ap-fetch.{nonce}"));
    fs::DirBuilder::new().mode(0o700).create(&dir).ok()?;
    let guard = Stage::unlocked(dir.clone());
    let file = dir.join("lines");
    fs::write(&file, out).ok()?;
    let taken = proxy::take(s, &file, nonce, &record_path(&q.out)).ok();
    drop(guard);
    taken
}
/// The record's `limits` of a launch on the PC (R63): the request's, without `writable`, `bwrap` and
/// `hidden` (this host's view, which the look does not have).
pub(super) fn limits_member(q: &Request) -> Value {
    let mut limits = json!({"scratch": q.limits.scratch});
    for (k, v) in &q.limits.given {
        limits[k] = v.clone();
    }
    limits
}
/// What the PC answered to the fetch of an author's patch (R84, R88).
pub(super) enum Fetched {
    /// The patch; empty when the tree is as it was sent. `after_restart` is true when made under a
    /// different PC boot id than the stage recorded.
    Patch { bytes: Vec<u8>, after_restart: bool },
    /// Neither a patch nor the launch's tree is there.
    Gone,
    /// The key's lock is busy on the PC; skip this key and continue collecting others.
    Busy,
    /// Making the patch timed out once (status 124 or 137); debt and tree stay.
    Slow,
    /// The tree was renamed aside on the PC to this path (`<work>/kept/<key>.<nonce>`).
    Kept(String),
    /// No answer: stop collecting; a later contact may have one.
    Silent,
    /// `pc_patch_too_large` over 8 MiB (with no tree naming this launch), or `pc_patch_refused`
    /// when the patch could not be made or the answer cannot be read.
    Bad(&'static str),
}
/// The fetch of an author's patch (R84), once the launch on the PC has ended.
pub(super) fn take_patch(s: &mut impl System, stages: &Stages, key: &str, nonce: &str) -> Fetched {
    let text = format!(
        "bash -c {} ap-stage-patch {} {} {} {}",
        quote(&format!("{MAKE_PATCH}{PATCH_FETCH}")),
        quote(&stages.work),
        quote(key),
        quote(nonce),
        quote(&PATCH_MAX.to_string())
    );
    let (program, args) = through_env(s, &["ssh", &stages.ssh, &text]);
    match s.call_limit(
        &program,
        &args,
        &Value::Null,
        PATCH_FETCH_MS,
        PATCH_MAX + 96,
    ) {
        Ok(reply) if reply.success => answer(&reply.stdout),
        Ok(reply) => match reply.exit {
            Some(code) if code != 0 && code != 255 => {
                eprintln!("ap run: patch fetch for {key} exited {code}");
                Fetched::Busy
            }
            _ => Fetched::Silent,
        },
        _ => Fetched::Silent,
    }
}
/// The answer of `PATCH_FETCH`.
fn answer(out: &[u8]) -> Fetched {
    const REFUSED: Fetched = Fetched::Bad("pc_patch_refused");
    const TOO_LARGE: Fetched = Fetched::Bad("pc_patch_too_large");
    let Some(at) = out.iter().position(|b| *b == b'\n') else {
        return REFUSED;
    };
    let head = String::from_utf8_lossy(&out[..at]);
    let size = |n: &str| {
        (!n.is_empty() && n.len() <= 20 && n.bytes().all(|c| c.is_ascii_digit()))
            .then(|| n.parse::<u64>().ok())
            .flatten()
    };
    if head == "none" {
        return Fetched::Gone;
    }
    if head == "busy" {
        return Fetched::Busy;
    }
    if head == "slow" {
        return Fetched::Slow;
    }
    if let Some(path) = head.strip_prefix("kept ") {
        return if path.starts_with('/')
            && !path.contains('\0')
            && !path.chars().any(char::is_control)
        {
            Fetched::Kept(path.to_owned())
        } else {
            REFUSED
        };
    }
    if let Some(n) = head.strip_prefix("too_large ").and_then(size) {
        return if n > PATCH_MAX { TOO_LARGE } else { REFUSED };
    }
    let bytes = &out[at + 1..];
    if let Some(rest) = head.strip_prefix("patch ") {
        let (num, after_restart) = match rest.strip_suffix(" after_restart") {
            Some(n) => (n, true),
            None => (rest, false),
        };
        return match size(num) {
            Some(n) if n > PATCH_MAX => TOO_LARGE,
            Some(n) if bytes.len() as u64 == n => Fetched::Patch {
                bytes: bytes.to_vec(),
                after_restart,
            },
            _ => REFUSED,
        };
    }
    REFUSED
}
/// Decodes one Git path token (optionally C-quoted) and strips the leading `a/` or `b/` prefix.
fn decode_git_path(raw: &[u8], prefix: &[u8]) -> Option<String> {
    let bytes = if raw.starts_with(b"\"") && raw.ends_with(b"\"") && raw.len() >= 2 {
        let inner = &raw[1..raw.len() - 1];
        let mut out = Vec::with_capacity(inner.len());
        let mut i = 0;
        while i < inner.len() {
            if inner[i] == b'\\' && i + 1 < inner.len() {
                i += 1;
                match inner[i] {
                    b'\\' => out.push(b'\\'),
                    b'"' => out.push(b'"'),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'a' => out.push(0x07),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0c),
                    b'v' => out.push(0x0b),
                    d @ b'0'..=b'3' if i + 2 < inner.len() => {
                        let (d2, d3) = (inner[i + 1], inner[i + 2]);
                        if (b'0'..=b'7').contains(&d2) && (b'0'..=b'7').contains(&d3) {
                            let val = (d - b'0') * 64 + (d2 - b'0') * 8 + (d3 - b'0');
                            out.push(val);
                            i += 2;
                        } else {
                            out.push(d);
                        }
                    }
                    other => out.push(other),
                }
            } else {
                out.push(inner[i]);
            }
            i += 1;
        }
        out
    } else {
        raw.to_vec()
    };
    let stripped = bytes.strip_prefix(prefix).unwrap_or(&bytes);
    Some(String::from_utf8_lossy(stripped).into_owned())
}
/// Extracts the `b/` path from a `diff --git <a_path> <b_path>` line.
fn diff_git_b_path(line: &[u8]) -> Option<String> {
    let rest = line.strip_prefix(b"diff --git ")?;
    if rest.starts_with(b"\"") {
        // Scan past the first quoted token.
        let mut i = 1;
        while i < rest.len() {
            if rest[i] == b'\\' {
                i += 2;
            } else if rest[i] == b'"' {
                i += 1;
                break;
            } else {
                i += 1;
            }
        }
        let b = rest.get(i..)?.strip_prefix(b" ")?;
        return decode_git_path(b, b"b/");
    }
    let idx = rest.find_b_prefix()?;
    decode_git_path(&rest[idx..], b"b/")
}
trait FindBPrefix {
    fn find_b_prefix(&self) -> Option<usize>;
}
impl FindBPrefix for [u8] {
    fn find_b_prefix(&self) -> Option<usize> {
        let mid = self.len() / 2;
        if self.get(mid).copied() == Some(b' ') && self.get(mid + 1..mid + 3) == Some(b"b/") {
            return Some(mid + 1);
        }
        self.windows(3).position(|w| w == b" b/").map(|p| p + 1)
    }
}
/// Returns `(count, paths)` for files in `bytes` that are new or changed and have 0 bytes, with
/// `paths` capped at `EMPTY_FILES_MAX` (20) and `count` always the full number. Deleted files are
/// excluded.
pub(super) fn empty_files(bytes: &[u8]) -> (usize, Vec<String>) {
    const EMPTY_SHA1: &[u8] = b"e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
    const EMPTY_SHA256: &[u8] = b"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let is_empty_oid = |oid: &[u8]| oid == EMPTY_SHA1 || oid == EMPTY_SHA256;
    let mut total = 0usize;
    let mut paths = Vec::new();
    let mut cur_path: Option<String> = None;
    let mut is_new = false;
    let mut is_deleted = false;
    let mut saw_index = false;
    let mut new_is_empty = false;
    let mut saw_content = false;
    let flush = |total: &mut usize,
                 paths: &mut Vec<String>,
                 cur_path: &mut Option<String>,
                 is_new: bool,
                 is_deleted: bool,
                 saw_index: bool,
                 new_is_empty: bool,
                 saw_content: bool| {
        if let Some(p) = cur_path.take()
            && !is_deleted
            && (new_is_empty || (is_new && !saw_index && !saw_content))
        {
            *total += 1;
            if paths.len() < EMPTY_FILES_MAX {
                paths.push(p);
            }
        }
    };
    for line in bytes.split(|b| *b == b'\n') {
        if line.starts_with(b"diff --git ") {
            flush(
                &mut total,
                &mut paths,
                &mut cur_path,
                is_new,
                is_deleted,
                saw_index,
                new_is_empty,
                saw_content,
            );
            cur_path = diff_git_b_path(line);
            is_new = false;
            is_deleted = false;
            saw_index = false;
            new_is_empty = false;
            saw_content = false;
        } else if cur_path.is_some() {
            if line.starts_with(b"new file mode ") {
                is_new = true;
            } else if line.starts_with(b"deleted file mode ") {
                is_deleted = true;
            } else if let Some(rest) = line.strip_prefix(b"index ") {
                saw_index = true;
                let range = rest.split(|b| *b == b' ').next().unwrap_or(rest);
                if let Some(pos) = range.windows(2).position(|w| w == b"..") {
                    let old_oid = &range[..pos];
                    let new_oid = &range[pos + 2..];
                    new_is_empty = is_empty_oid(new_oid) && old_oid != new_oid;
                }
            } else if line.starts_with(b"+++ ") && line != b"+++ /dev/null" {
                if let Some(p) = decode_git_path(&line[4..], b"b/") {
                    cur_path = Some(p);
                }
            } else if line.starts_with(b"@@ ")
                || line.starts_with(b"GIT binary patch")
                || line.starts_with(b"literal ")
            {
                saw_content = true;
            }
        }
    }
    flush(
        &mut total,
        &mut paths,
        &mut cur_path,
        is_new,
        is_deleted,
        saw_index,
        new_is_empty,
        saw_content,
    );
    (total, paths)
}
/// The file that says that an author's launch on the PC may still owe its patch (R88 (d)), locked
/// while the `ap run` that made the launch lives.
pub(super) struct Owed(PathBuf, File);
impl Owed {
    /// The PC answered, or nothing was launched: nothing is owed. Remove the file before
    /// unlocking so another caller cannot acquire the lock on a settled debt file; unlock
    /// explicitly so a child forked by another thread cannot keep the flock alive.
    pub(super) fn settle(self) {
        self.settle_with(
            |p| {
                let _ = fs::remove_file(p);
            },
            |f| {
                let _ = f.unlock();
            },
        );
    }
    fn settle_with(self, remove: impl FnOnce(&Path), unlock: impl FnOnce(&File)) {
        remove(&self.0);
        unlock(&self.1);
    }
}
/// Where a patch of the launch `nonce` goes when the directory of its `out` cannot take it (R88 (g)):
/// beside the file of its fetch.
pub(super) fn aside(s: &impl System, nonce: &str) -> PathBuf {
    owed_dir(s).join(format!("{nonce}.patch"))
}
/// The directory of those files, beside the egress log.
pub(crate) fn owed_dir(s: &impl System) -> PathBuf {
    Path::new(&proxy::log_path(s)).with_file_name("pc-patches")
}
/// Creates, locks, writes and syncs one debt file and its directory; removes the file it created
/// if any step fails.
fn write_debt(
    path: &Path,
    text: &[u8],
    write: impl FnOnce(&mut File, &[u8]) -> std::io::Result<()>,
) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    if let Err(e) = f
        .lock()
        .and_then(|()| write(&mut f, text))
        .and_then(|()| f.sync_all())
        .and_then(|()| super::sync_parent(path))
    {
        let _ = fs::remove_file(path);
        return Err(e);
    }
    Ok(f)
}
/// Creates `dir` (and any missing ancestors) with mode `0o700`, syncing each created directory's
/// parent entry so every directory entry that was created is durable (`specs/ap/run.md` R88 (d)).
fn create_dir_synced_with(
    dir: &Path,
    mut mkdir: impl FnMut(&Path) -> std::io::Result<()>,
    mut sync_dir: impl FnMut(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let mut missing = Vec::new();
    let mut cur = dir;
    while !cur.as_os_str().is_empty() {
        match fs::symlink_metadata(cur) {
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                missing.push(cur.to_path_buf());
                match cur.parent() {
                    Some(p) if !p.as_os_str().is_empty() => cur = p,
                    _ => break,
                }
            }
            Err(_) => break,
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    missing.reverse();
    for path in &missing {
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        match mkdir(path) {
            Ok(()) => {
                if let Err(e) = sync_dir(parent) {
                    let _ = fs::remove_dir(path);
                    return Err(e);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && path.is_dir() => {
                sync_dir(parent)?;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
fn create_dir_synced(dir: &Path) -> std::io::Result<()> {
    create_dir_synced_with(
        dir,
        |p| fs::DirBuilder::new().mode(0o700).create(p),
        |p| File::open(p).and_then(|d| d.sync_all()),
    )
}
/// Writes the debt file for an author's launch about to start (R88 (d)). On failure, returns a
/// sanitized detail naming the file and error so the caller refuses the launch as `pc_patch_owed`
/// without starting it.
pub(super) fn owe(
    s: &impl System,
    q: &Request,
    p: &Placed,
    nonce: &str,
    unit: &str,
) -> Result<Owed, String> {
    let dir = owed_dir(s);
    let path = dir.join(format!("{nonce}.json"));
    let text = json!({"out": q.out, "unit": unit, "nonce": nonce, "key": p.key,
        "ssh": p.stages.ssh, "work": p.stages.work});
    let made = create_dir_synced(&dir).and_then(|()| {
        write_debt(
            &path,
            text.to_string().as_bytes(),
            <File as Write>::write_all,
        )
    });
    match made {
        Ok(f) => Ok(Owed(path, f)),
        Err(e) => {
            let detail = sanitize_detail(&format!("{}: {e}", path.display()));
            eprintln!("ap run: {detail}; author launch refused (pc_patch_owed)");
            Err(detail)
        }
    }
}
fn is_key(s: &str) -> bool {
    s.len() == 16
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}
/// Best-effort key extraction for an unreadable debt file: from its parsed `"key"` or from a
/// truncated JSON `"key": "<16-hex>"`. Debt files are named `<nonce>.json`, never by key.
fn key_from_debt(bytes: Option<&[u8]>, owed: Option<&Value>) -> Option<String> {
    if let Some(k) = owed.and_then(|v| v["key"].as_str()).filter(|k| is_key(k)) {
        return Some(k.to_owned());
    }
    if let Some(text) = bytes.and_then(|b| std::str::from_utf8(b).ok())
        && let Some(pos) = text.find("\"key\"")
        && let Some(rest) = text[pos + 5..].trim_start().strip_prefix(':')
        && let Some(rest) = rest.trim_start().strip_prefix('"')
        && let Some(end) = rest.find('"')
        && is_key(&rest[..end])
    {
        return Some(rest[..end].to_owned());
    }
    None
}
/// What `collect` found for the launch's own key on the same stage account (R88 (d)).
pub(super) struct Collected {
    pub(super) owed: bool,
    pub(super) detail: Option<String>,
}
/// The patches earlier launches of the same stage account still owe (R88 (d)), fetched now that the
/// PC has answered: each whose `ap run` and scope have ended, up to the first that gets no answer.
/// Reports whether any patch remains owed for `q`'s own key on the same stage account, and names
/// any unreadable debt file(s) blocking that key in `detail`.
pub(super) fn collect(s: &mut impl System, q: &Request) -> Collected {
    let Some(stages) = q.pc.as_ref().and_then(|p| p.stages.clone()) else {
        return Collected {
            owed: false,
            detail: None,
        };
    };
    let target_key = key_of(&q.cwd);
    collect_for(s, &stages, &target_key)
}
pub(super) fn collect_for(s: &mut impl System, stages: &Stages, target_key: &str) -> Collected {
    collect_for_with(s, stages, target_key, Owed::settle)
}
fn collect_for_with(
    s: &mut impl System,
    stages: &Stages,
    target_key: &str,
    settle: impl FnOnce(Owed),
) -> Collected {
    let mut settle = Some(settle);
    let mut paths: Vec<PathBuf> = fs::read_dir(owed_dir(s))
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    paths.retain(|p| p.extension().is_some_and(|x| x == "json"));
    paths.sort();
    let mut silent = false;
    let mut owed_for_key = false;
    let mut unreadable = Vec::new();
    for path in paths {
        // Another call that held the lock may have settled the file before this one got it.
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                eprintln!(
                    "ap run: {}: unreadable debt file ({e}); key unknown, not blocking",
                    path.display()
                );
                continue;
            }
        };
        struct HeldLock(Option<File>, bool);
        impl Drop for HeldLock {
            fn drop(&mut self) {
                if self.1
                    && let Some(f) = &self.0
                {
                    let _ = f.unlock();
                }
            }
        }
        let locked = file.try_lock().is_err();
        // Unlock explicitly on drop so a child forked by another thread during this call cannot
        // keep the flock alive after `file` closes.
        let mut held_lock = HeldLock(Some(file), !locked);
        if !path.exists() {
            continue;
        }
        let raw = fs::read(&path).ok();
        let parsed = raw
            .as_deref()
            .and_then(|b| serde_json::from_slice::<Value>(b).ok());
        let owed = parsed.as_ref().unwrap_or(&Value::Null);
        let member = |k: &str| owed[k].as_str();
        let (Some(out), Some(unit), Some(nonce), Some(key)) = (
            member("out"),
            member("unit"),
            member("nonce"),
            member("key"),
        ) else {
            if member("ssh").is_some_and(|v| v != stages.ssh)
                || member("work").is_some_and(|v| v != stages.work)
            {
                continue;
            }
            if let Some(key) = key_from_debt(raw.as_deref(), parsed.as_ref()) {
                if key == target_key {
                    owed_for_key = true;
                    let p = path.display().to_string();
                    eprintln!("ap run: {p}: unreadable debt file; blocking key {key}");
                    unreadable.push(p);
                }
            } else {
                eprintln!(
                    "ap run: {}: unreadable debt file; key unknown, not blocking",
                    path.display()
                );
            }
            continue;
        };
        let same = member("ssh") == Some(&stages.ssh) && member("work") == Some(&stages.work);
        if !same {
            continue;
        }
        if locked || !super::ended(s, unit) {
            owed_for_key |= key == target_key;
            continue;
        }
        if silent {
            owed_for_key |= key == target_key;
            continue;
        }
        match take_patch(s, stages, key, nonce) {
            Fetched::Silent => {
                silent = true;
                owed_for_key |= key == target_key;
            }
            Fetched::Busy | Fetched::Slow => {
                owed_for_key |= key == target_key;
            }
            fetched => {
                if super::late_patch(s, out, unit, nonce, &stages.work, fetched) {
                    held_lock.1 = false;
                    if let Some(f) = held_lock.0.take() {
                        match settle.take() {
                            Some(settle) => settle(Owed(path, f)),
                            None => Owed(path, f).settle(),
                        }
                    }
                } else {
                    owed_for_key |= key == target_key;
                }
            }
        }
    }
    let detail = (!unreadable.is_empty()).then(|| sanitize_detail(&unreadable.join(", ")));
    Collected {
        owed: owed_for_key,
        detail,
    }
}
/// The names an author's patch never touches (R84): Git's own, those where Git or an agent CLI of
/// this host reads hooks and settings, `.agents`, where agent CLIs read skills and instructions,
/// `.gitignore`, whose new rules could hide the files the same patch makes, `.gitattributes`, whose
/// `-diff` hides a change from who reads the diff, and `.gitmodules`, which names the addresses
/// Git fetches submodules from.
const GUARDED: [&str; 10] = [
    ".git",
    ".claude",
    ".gemini",
    ".codex",
    ".agents",
    ".githooks",
    ".mcp.json",
    ".gitignore",
    ".gitattributes",
    ".gitmodules",
];
/// The instruction file names an author's patch may touch only when the request's
/// `instruction_files` names that exact relative path byte for byte (R84).
const INSTRUCTION_FILES: [&str; 5] = [
    "AGENTS.md",
    "AGENTS.override.md",
    "CLAUDE.md",
    "CLAUDE.local.md",
    "GEMINI.md",
];
/// Validates `instruction_files` (R84): 1 to 20 distinct relative paths separated by `/` whose last
/// component is one of `INSTRUCTION_FILES` in exact spelling, with no leading `/`, no empty, `.` or
/// `..` component, and no control character.
pub(super) fn parse_instruction_files(v: &Value) -> Result<Vec<String>, ()> {
    let list = v
        .as_array()
        .filter(|a| (1..=20).contains(&a.len()))
        .ok_or(())?;
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let path = item.as_str().ok_or(())?;
        if path.starts_with('/') || path.chars().any(char::is_control) {
            return Err(());
        }
        let mut last = "";
        for part in path.split('/') {
            if part.is_empty() || part == "." || part == ".." {
                return Err(());
            }
            last = part;
        }
        if !INSTRUCTION_FILES.contains(&last) || out.iter().any(|p| p == path) {
            return Err(());
        }
        out.push(path.to_owned());
    }
    Ok(out)
}
/// The record's `instruction_files` member: null when empty (absent).
pub(super) fn instruction_files_member(list: &[String]) -> Value {
    if list.is_empty() {
        Value::Null
    } else {
        json!(list)
    }
}
/// The allowed instruction files read from an earlier run's record (R88): empty when absent or
/// null, `None` when malformed.
pub(super) fn instruction_files_from_record(record: &Value) -> Option<Vec<String>> {
    match record.get("instruction_files") {
        None | Some(Value::Null) => Some(vec![]),
        Some(v) => parse_instruction_files(v).ok(),
    }
}
/// Why a patch from the PC was refused, with the offending path when one path caused it (R84).
#[derive(Debug)]
pub(super) struct PatchErr {
    pub(super) reason: &'static str,
    pub(super) detail: Option<String>,
}
impl PatchErr {
    pub(super) fn of(reason: &'static str) -> Self {
        Self {
            reason,
            detail: None,
        }
    }
    fn path(reason: &'static str, path: &str) -> Self {
        Self {
            reason,
            detail: Some(sanitize_detail(path)),
        }
    }
}
const PATCH_DETAIL_MAX: usize = 300;
/// Replaces control characters with `?` and truncates to at most 300 UTF-8 bytes.
pub(super) fn sanitize_detail(path: &str) -> String {
    let mut out = String::new();
    for ch in path.chars() {
        let c = if ch.is_control() { '?' } else { ch };
        if out.len() + c.len_utf8() > PATCH_DETAIL_MAX {
            break;
        }
        out.push(c);
    }
    out
}
/// Whether every mode the patch names is a regular file's (no symlink, no submodule) and no line
/// renames or copies: the PC's side makes its patch with `--no-renames` (R84). Returns `None` when
/// all modes are plain; else `Some(section)` with the 0-based `diff --git` section index of the
/// bad mode line (`None` for rename/copy lines or before any `diff --git`).
fn bad_mode_section(bytes: &[u8]) -> Option<Option<usize>> {
    const MODES: [&[u8]; 4] = [
        b"new file mode ",
        b"deleted file mode ",
        b"old mode ",
        b"new mode ",
    ];
    let mut section: Option<usize> = None;
    for line in bytes.split(|b| *b == b'\n') {
        if line.starts_with(b"diff --git ") {
            section = Some(section.map_or(0, |n| n + 1));
            continue;
        }
        if line.starts_with(b"rename ") || line.starts_with(b"copy ") {
            return Some(None);
        }
        let bad = MODES
            .iter()
            .find_map(|p| line.strip_prefix(*p))
            .or_else(|| {
                line.strip_prefix(b"index ")
                    .and_then(|rest| rest.splitn(2, |b| *b == b' ').nth(1))
            })
            .is_some_and(|mode| mode != b"100644" && mode != b"100755");
        if bad {
            return Some(section);
        }
    }
    None
}
/// What one section of a screened patch did to its path (R88 (g)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PatchKind {
    Modified,
    Created,
    Deleted,
    Renamed,
}
/// One screened patch path and its change kind, used to sync applied files and directories
/// without reading the tree anew (R88 (g)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PatchPath {
    pub(super) path: String,
    pub(super) kind: PatchKind,
}
/// A patch from the PC that passed the screen (R84, R88 (f)), the only thing `apply` takes. The file
/// is sealed memory: what Git screened there is what it applies, whatever another process does.
pub(super) struct Screened<'a> {
    bytes: &'a [u8],
    file: File,
    pub(super) top: PathBuf,
    pub(super) entries: Vec<PatchPath>,
}
impl Screened<'_> {
    /// The sealed file, by a path that Git, a child of this process, opens.
    fn path(&self) -> String {
        use std::os::fd::AsRawFd;
        format!("/proc/{}/fd/{}", std::process::id(), self.file.as_raw_fd())
    }
}
/// The bytes in a memory file that can neither change nor be opened to change.
fn sealed(bytes: &[u8]) -> std::io::Result<File> {
    use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
    let flags = MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING;
    let mut file = File::from(memfd_create("ap-patch", flags)?);
    file.write_all(bytes)?;
    fcntl_add_seals(
        &file,
        SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL,
    )?;
    Ok(file)
}
/// The commit `cwd` stands at, None when Git cannot say: read just before the screen, whose verdict
/// holds for it alone, and named in the record (R88 (f)).
pub(super) fn head(s: &mut impl System, cwd: &str) -> Option<String> {
    let clean = super::base_env(s, &[]);
    super::git(
        s,
        &clean,
        cwd,
        &["rev-parse", "-q", "--verify", "HEAD^{commit}"],
    )
    .ok()
    .filter(|r| r.success)
    .and_then(|r| check::line(r.stdout))
}
/// The number of sections a patch says it has: its `diff --git` lines. Every line of a hunk begins
/// with another character, and a line of binary data holds no space.
fn sections(bytes: &[u8]) -> usize {
    bytes
        .split(|b| *b == b'\n')
        .filter(|l| l.starts_with(b"diff --git "))
        .count()
}
/// Classifies each `diff --git` section of a patch from its header lines alone.
pub(super) fn patch_kinds(bytes: &[u8]) -> Vec<PatchKind> {
    let mut kinds = Vec::new();
    let mut in_section = false;
    let mut in_header = false;
    let mut is_new = false;
    let mut is_deleted = false;
    let mut is_renamed = false;
    let kind_of = |is_new: bool, is_deleted: bool, is_renamed: bool| {
        if is_renamed {
            PatchKind::Renamed
        } else if is_new {
            PatchKind::Created
        } else if is_deleted {
            PatchKind::Deleted
        } else {
            PatchKind::Modified
        }
    };
    for line in bytes.split(|b| *b == b'\n') {
        if line.starts_with(b"diff --git ") {
            if in_section {
                kinds.push(kind_of(is_new, is_deleted, is_renamed));
            }
            in_section = true;
            in_header = true;
            is_new = false;
            is_deleted = false;
            is_renamed = false;
        } else if in_header {
            if line.starts_with(b"@@ ") || line.starts_with(b"GIT binary patch") {
                in_header = false;
            } else if line.starts_with(b"new file mode ") || line == b"--- /dev/null" {
                is_new = true;
            } else if line.starts_with(b"deleted file mode ") || line == b"+++ /dev/null" {
                is_deleted = true;
            } else if line.starts_with(b"rename from ") || line.starts_with(b"rename to ") {
                is_renamed = true;
            }
        }
    }
    if in_section {
        kinds.push(kind_of(is_new, is_deleted, is_renamed));
    }
    kinds
}
/// Syncs every file an applied patch wrote or created and the directory of every modified,
/// created, renamed or deleted path (walking up through all parent directories to `top`,
/// inclusive, skipping `NotFound` only on pruned parents of deleted paths), using the paths
/// already screened rather than reading the tree anew (R88 (g)). Files are synced before their
/// directories.
pub(super) fn sync_applied(
    top: &Path,
    entries: &[PatchPath],
    mut sync_file: impl FnMut(&Path, &File) -> std::io::Result<()>,
    mut sync_dir: impl FnMut(&Path, &File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use rustix::fs::{Mode, OFlags, open};
    use std::collections::BTreeSet;
    let file_flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    for entry in entries {
        if entry.kind == PatchKind::Deleted {
            continue;
        }
        let full = top.join(&entry.path);
        let fd = open(&full, file_flags, Mode::empty()).map_err(std::io::Error::from)?;
        let file = File::from(fd);
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::other(format!(
                "{}: not a regular file",
                full.display()
            )));
        }
        sync_file(&full, &file)?;
    }
    let mut synced_dirs = BTreeSet::new();
    // Strict dirs (modified/created/renamed) first so a missing dir required by a write or create
    // is never skipped when another entry deleted a sibling under the same parent.
    for strict in [true, false] {
        for entry in entries {
            let matches = if strict {
                matches!(
                    entry.kind,
                    PatchKind::Modified | PatchKind::Created | PatchKind::Renamed
                )
            } else {
                entry.kind == PatchKind::Deleted
            };
            if !matches {
                continue;
            }
            let full = top.join(&entry.path);
            let mut cur = full.parent().unwrap_or(top);
            while cur.starts_with(top) {
                if synced_dirs.insert(cur.to_path_buf()) {
                    match open(cur, dir_flags, Mode::empty()) {
                        Ok(fd) => {
                            let dir = File::from(fd);
                            sync_dir(cur, &dir)?;
                        }
                        Err(e) if !strict && e == rustix::io::Errno::NOENT && cur != top => {
                            // `git apply` removes empty parent directories after deleting their
                            // last file; keep walking up to sync the surviving ancestor.
                            synced_dirs.remove(cur);
                        }
                        Err(e) => return Err(std::io::Error::from(e)),
                    }
                }
                if cur == top {
                    break;
                }
                match cur.parent() {
                    Some(p) => cur = p,
                    None => break,
                }
            }
        }
    }
    Ok(())
}
/// Every way a patch comes back from the PC goes through here (R88 (f)), before anything of it
/// touches `cwd` and before the record names it. An empty patch has nothing to screen.
pub(super) fn screened<'a>(
    s: &mut impl System,
    cwd: &str,
    bytes: &'a [u8],
    instruction_files: &[String],
) -> Result<Screened<'a>, PatchErr> {
    if bytes.len() as u64 > PATCH_MAX {
        return Err(PatchErr::of("pc_patch_too_large"));
    }
    let file = sealed(bytes).map_err(|_| PatchErr::of("pc_patch_refused"))?;
    let mut patch = Screened {
        bytes,
        file,
        top: PathBuf::new(),
        entries: Vec::new(),
    };
    if !bytes.is_empty() {
        let clean = super::base_env(s, &[]);
        let (top, entries) = screen(s, &clean, cwd, &patch.path(), bytes, instruction_files)?;
        patch.top = top;
        patch.entries = entries;
    }
    Ok(patch)
}
/// The screen of an author's patch before anything of it is applied (R84): `pc_patch_unsafe` when
/// it creates or changes a symlink or a submodule, holds a section whose old and new names differ
/// or one without its `diff --git` line, touches a path with a component of `GUARDED`, touches a
/// path with a component of `INSTRUCTION_FILES` unless `instruction_files` holds that exact
/// relative path byte for byte, or writes a path Git ignores; `pc_patch_refused` when Git cannot say.
fn screen(
    s: &mut impl System,
    env: &[(String, String)],
    cwd: &str,
    file: &str,
    bytes: &[u8],
    instruction_files: &[String],
) -> Result<(PathBuf, Vec<PatchPath>), PatchErr> {
    const REFUSED: &str = "pc_patch_refused";
    const UNSAFE: &str = "pc_patch_unsafe";
    let bad_mode = bad_mode_section(bytes);
    // The paths as `git apply` itself reads them. It lists one name a section, the new one; read in
    // reverse it lists the old one, the sections last first. A section of two names (with no
    // `rename` line, too) deletes the first and makes the second in its mode, so it is refused.
    let mut names = |words: &[&str]| {
        super::git(s, env, cwd, words)
            .ok()
            .filter(|r| r.success)
            .map(|r| r.stdout)
            .ok_or_else(|| PatchErr::of(REFUSED))
    };
    let (listed, reversed) = match (
        names(&["apply", "--numstat", "-z", file]),
        names(&["apply", "-R", "--numstat", "-z", file]),
    ) {
        (Ok(l), Ok(r)) => (l, r),
        _ if bad_mode.is_some() => return Err(PatchErr::of(UNSAFE)),
        (Err(e), _) | (_, Err(e)) => return Err(e),
    };
    let path_of = |record: &[u8]| -> Option<Vec<u8>> {
        record.splitn(3, |b| *b == b'\t').nth(2).map(<[u8]>::to_vec)
    };
    let new = listed.split(|b| *b == 0).filter(|r| !r.is_empty());
    let old = reversed.split(|b| *b == 0).filter(|r| !r.is_empty());
    let mut old: Vec<_> = old.map(path_of).collect();
    old.reverse();
    if new.map(path_of).collect::<Vec<_>>() != old {
        return Err(PatchErr::of(UNSAFE));
    }
    // Git also applies a section of `---` and `+++` alone; the PC's side makes none.
    if old.len() != sections(bytes) {
        return Err(PatchErr::of(UNSAFE));
    }
    if let Some(bad) = bad_mode {
        if let Some(path) = bad
            .and_then(|idx| old.get(idx))
            .and_then(|p| p.as_deref())
            .and_then(|p| std::str::from_utf8(p).ok())
        {
            return Err(PatchErr::path(UNSAFE, path));
        }
        return Err(PatchErr::of(UNSAFE));
    }
    let mut paths = vec![];
    let mut raw_paths = vec![];
    for path in old {
        let path = path.ok_or_else(|| PatchErr::of(REFUSED))?;
        let path = std::str::from_utf8(&path).map_err(|_| PatchErr::of(UNSAFE))?;
        if path
            .split('/')
            .any(|part| GUARDED.iter().any(|d| part.eq_ignore_ascii_case(d)))
        {
            return Err(PatchErr::path(UNSAFE, path));
        }
        if path.split('/').any(|part| {
            INSTRUCTION_FILES
                .iter()
                .any(|d| part.eq_ignore_ascii_case(d))
        }) && !instruction_files.iter().any(|allowed| allowed == path)
        {
            return Err(PatchErr::path(UNSAFE, path));
        }
        // `./`: a name that starts with `:` is a path, not pathspec magic.
        paths.push(format!("./{path}"));
        raw_paths.push(path.to_owned());
    }
    if paths.is_empty() {
        return Err(PatchErr::of(REFUSED));
    }
    let top = super::git(s, env, cwd, &["rev-parse", "--show-toplevel"])
        .ok()
        .filter(|r| r.success)
        .and_then(|r| check::line(r.stdout))
        .ok_or_else(|| PatchErr::of(REFUSED))?;
    for chunk in paths.chunks(100) {
        let chunk_vec: Vec<&str> = chunk.iter().map(String::as_str).collect();
        // What the index holds there now, so that a section without a mode line is seen too.
        let mut words = vec!["--literal-pathspecs", "ls-files", "-s", "-z", "--"];
        words.extend(&chunk_vec);
        let held = super::git(s, env, &top, &words)
            .ok()
            .filter(|r| r.success)
            .ok_or_else(|| PatchErr::of(REFUSED))?
            .stdout;
        let held: Vec<&[u8]> = held.split(|b| *b == 0).collect();
        if let Some(entry) = held
            .iter()
            .find(|e| e.starts_with(b"120000 ") || e.starts_with(b"160000 "))
        {
            let path = entry
                .splitn(2, |b| *b == b'\t')
                .nth(1)
                .map(|p| String::from_utf8_lossy(p));
            return Err(match path {
                Some(p) => PatchErr::path(UNSAFE, &p),
                None => PatchErr::of(UNSAFE),
            });
        }
        // `check-ignore` takes a path as a pattern: a new `*.env` beside a tracked `keep.env` is "not
        // ignored". So the paths the index does not hold by their literal name are asked again with
        // `--no-index`. The first call stays: it alone fails for a path inside a submodule.
        let tracked: Vec<&[u8]> = held
            .iter()
            .filter_map(|e| e.splitn(2, |b| *b == b'\t').nth(1))
            .collect();
        let new: Vec<&str> = chunk_vec
            .iter()
            .copied()
            .filter(|p| !tracked.contains(&&p.as_bytes()[2..]))
            .collect();
        let mut asks = vec![
            [
                &["-c", "core.quotepath=false", "check-ignore", "--"][..],
                &chunk_vec,
            ]
            .concat(),
        ];
        if !new.is_empty() {
            asks.push(
                [
                    &[
                        "-c",
                        "core.quotepath=false",
                        "check-ignore",
                        "--no-index",
                        "--",
                    ][..],
                    &new,
                ]
                .concat(),
            );
        }
        for words in asks {
            // Exit 1: none of them is ignored; 0: one is.
            let reply = super::git(s, env, &top, &words).map_err(|_| PatchErr::of(REFUSED))?;
            match reply.exit {
                Some(1) => {}
                Some(0) => {
                    let path = reply
                        .stdout
                        .split(|b| *b == b'\n')
                        .find(|l| !l.is_empty())
                        .map(|l| {
                            let s = String::from_utf8_lossy(l);
                            s.strip_prefix("./")
                                .map(str::to_owned)
                                .unwrap_or_else(|| s.into_owned())
                        });
                    return Err(match path {
                        Some(p) => PatchErr::path(UNSAFE, &p),
                        None => PatchErr::of(UNSAFE),
                    });
                }
                _ => return Err(PatchErr::of(REFUSED)),
            }
        }
    }
    let kinds = patch_kinds(bytes);
    if kinds.len() != raw_paths.len() {
        return Err(PatchErr::of(UNSAFE));
    }
    let entries = raw_paths
        .into_iter()
        .zip(kinds)
        .map(|(path, kind)| PatchPath { path, kind })
        .collect();
    Ok((PathBuf::from(top), entries))
}
/// The apply of an author's patch to `cwd` (R84): `cwd` must still be at the commit the launch was
/// sent and have nothing to commit, and the patch, which passed the screen, must apply there whole
/// (`git apply --check`); then it is applied to the working tree alone, so `HEAD` and the index stay
/// as they were. Returns the record's `patch` (`sha256`, `bytes`, `files`; the caller adds the
/// commit the screen saw), or `pc_patch_refused` with `cwd` as it was: a patch that applied in part
/// is undone (the files it named, back to `HEAD`, and the files it made, removed).
pub(super) fn apply<I: System>(
    s: &mut I,
    q: &Request,
    staged: &Staged,
    patch: &Screened,
) -> Result<Value, &'static str> {
    const REFUSED: &str = "pc_patch_refused";
    let bytes = patch.bytes;
    let clean = super::base_env(s, &[]);
    let git = |s: &mut I, words: &[&str]| {
        super::git(s, &clean, &q.cwd, words)
            .ok()
            .filter(|r| r.success)
            .map(|r| r.stdout)
    };
    // `cwd` as the launch left it: the same commit, nothing to commit.
    let head = git(s, &["rev-parse", "-q", "--verify", "HEAD^{commit}"])
        .and_then(check::line)
        .ok_or(REFUSED)?;
    let status = git(s, &["status", "--porcelain", "--ignore-submodules=all"]).ok_or(REFUSED)?;
    if head != staged.head || !status.is_empty() {
        return Err(REFUSED);
    }
    let files = sections(bytes);
    let member = json!({"sha256": digest(bytes), "bytes": bytes.len(), "files": files});
    if files == 0 {
        return if bytes.is_empty() {
            Ok(member)
        } else {
            Err(REFUSED)
        };
    }
    let file = patch.path();
    let words = |check: bool| {
        let mut w = vec!["apply", "--binary", "--whitespace=nowarn"];
        if check {
            w.push("--check");
        }
        w.push(file.as_str());
        w
    };
    if git(s, &words(true)).is_none() {
        return Err(REFUSED);
    }
    let git_rw = |s: &mut I, words: &[&str]| {
        super::git_rw(s, &clean, &q.cwd, words)
            .ok()
            .filter(|r| r.success)
            .map(|r| r.stdout)
    };
    if git_rw(s, &words(false)).is_none() {
        // Back to `HEAD` and the clean state read above: a file the patch made is untracked, a
        // file it changed or removed is tracked.
        let _ = git_rw(s, &["checkout", "-q", "-f", "HEAD", "--", "."]);
        let _ = git_rw(s, &["clean", "-q", "-f", "-d"]);
        return Err(REFUSED);
    }
    Ok(member)
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: specs/ap/run.md#R93
    #[test]
    fn r93_a_lost_link_is_told_with_its_last_word_and_what_became_of_its_patch() {
        let say = |role: &str, exit: i32, last: Option<&str>, record: Value| {
            lost_line(role, Some(exit), "/o/a.md.run.json", last, &record)
        };
        let waits = json!({"state": "failed", "patch": null, "patch_reason": "pc_patch_waiting"});
        assert_eq!(
            say("implementer", 255, None, waits.clone()).unwrap(),
            "ap run: /o/a.md.run.json: the link to the PC ended, it had said nothing; whatever it had changed is still on the PC: the next `ap run` that the PC answers fetches it, names the file and does not apply it; nothing runs this order again by itself"
        );
        for (patch, reason, detail, part) in [
            (
                json!({"path": "/o/a.md.patch"}),
                "not_ok",
                json!(null),
                "; its patch is kept at /o/a.md.patch and is not applied;",
            ),
            (
                json!(null),
                "pc_patch_kept_on_pc",
                json!("/w/kept/k.n"),
                "; its work stays on the PC: /w/kept/k.n;",
            ),
            (
                json!(null),
                "launch",
                json!(null),
                "; it had changed nothing;",
            ),
            (
                json!(null),
                "pc_patch_lost",
                json!(null),
                "; no patch of it lies here (pc_patch_lost);",
            ),
            (
                json!(null),
                "pc_patch_too_large",
                json!(null),
                "; no patch of it lies here (pc_patch_too_large);",
            ),
        ] {
            let record = json!({"state": "timeout", "patch": patch, "patch_reason": reason, "patch_detail": detail});
            let line = say("fixer", 255, Some("2026-12-31T12:07:46Z"), record).unwrap();
            assert!(
                line.contains("its last word came at 2026-12-31T12:07:46Z; ")
                    && line.contains(part),
                "{line}"
            );
        }
        // A result that came before the link ended is a good end, its patch applied: no line.
        let ok = json!({"state": "ok", "patch": {"applied": null}});
        assert_eq!(say("implementer", 255, None, ok), None);
        // The result came, the link ended, and the patch waits on the PC: that is easy to miss.
        for reason in ["pc_patch_waiting", "pc_patch_lost", "not_applicable"] {
            let record = json!({"state": "ok", "patch": null, "patch_reason": reason});
            assert!(say("implementer", 255, None, record).is_some(), "{reason}");
        }
        assert_eq!(say("implementer", 1, None, waits.clone()), None);
        assert_eq!(say("reviewer", 255, None, waits), None);
    }

    // spec: specs/ap/run.md#R88
    #[test]
    fn debt_write_failure_leaves_no_file() {
        let dir = std::env::temp_dir().join(format!(
            "ap-debt-test-{}",
            new_session_id(&crate::host::Host).unwrap()
        ));
        fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("fail.json");
        let err = write_debt(&bad, b"{\"key\":\"0123456789abcdef\"}", |f, b| {
            f.write_all(&b[..5])?;
            Err(std::io::Error::other("write failed"))
        });
        assert!(err.is_err());
        assert!(
            !bad.exists(),
            "partial debt file must be removed on failure"
        );

        let ok = dir.join("ok.json");
        let file = write_debt(
            &ok,
            b"{\"key\":\"0123456789abcdef\"}",
            <File as Write>::write_all,
        )
        .unwrap();
        drop(file);
        assert_eq!(fs::read(&ok).unwrap(), b"{\"key\":\"0123456789abcdef\"}");
        let _ = fs::remove_dir_all(&dir);
    }

    // spec: specs/ap/run.md#R88
    #[test]
    fn key_from_debt_reads_content_not_name() {
        assert_eq!(key_from_debt(None, None), None);
        assert_eq!(
            key_from_debt(Some(b"{\"key\":\"0123456789abcdef\",\"out\":"), None),
            Some("0123456789abcdef".to_owned())
        );
    }

    // spec: specs/ap/run.md#R88
    #[test]
    fn pc_r88_create_dir_synced_syncs_every_created_dir_entry() {
        let root = std::env::temp_dir().join(format!(
            "ap-mkdir-sync-{}",
            new_session_id(&crate::host::Host).unwrap()
        ));
        fs::create_dir_all(&root).unwrap();
        let sub = root.join("sub");
        let target = sub.join("pc-patches");
        let calls = std::cell::RefCell::new(Vec::new());
        create_dir_synced_with(
            &target,
            |p| {
                calls.borrow_mut().push(format!("mkdir:{}", p.display()));
                fs::DirBuilder::new().mode(0o700).create(p)
            },
            |p| {
                calls.borrow_mut().push(format!("sync_dir:{}", p.display()));
                File::open(p).and_then(|d| d.sync_all())
            },
        )
        .unwrap();
        assert_eq!(
            *calls.borrow(),
            vec![
                format!("mkdir:{}", sub.display()),
                format!("sync_dir:{}", root.display()),
                format!("mkdir:{}", target.display()),
                format!("sync_dir:{}", sub.display()),
            ]
        );

        // Existing directory: no mkdir or sync.
        calls.borrow_mut().clear();
        create_dir_synced_with(
            &target,
            |p| {
                calls.borrow_mut().push(format!("mkdir:{}", p.display()));
                Ok(())
            },
            |p| {
                calls.borrow_mut().push(format!("sync_dir:{}", p.display()));
                Ok(())
            },
        )
        .unwrap();
        assert!(
            calls.borrow().is_empty(),
            "unexpected calls: {:?}",
            calls.borrow()
        );

        // Parent sync failure is propagated.
        let fail_target = root.join("fail-dir");
        let err = create_dir_synced_with(
            &fail_target,
            |p| fs::DirBuilder::new().mode(0o700).create(p),
            |_| Err(std::io::Error::other("injected sync failure")),
        );
        assert!(err.is_err());

        // Race (AlreadyExists with existing dir) still syncs its parent entry.
        let race_new = root.join("race-new");
        let race_calls = std::cell::RefCell::new(Vec::new());
        create_dir_synced_with(
            &race_new,
            |p| {
                race_calls
                    .borrow_mut()
                    .push(format!("mkdir:{}", p.display()));
                fs::create_dir(p)?;
                Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists))
            },
            |p| {
                race_calls
                    .borrow_mut()
                    .push(format!("sync_dir:{}", p.display()));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            *race_calls.borrow(),
            vec![
                format!("mkdir:{}", race_new.display()),
                format!("sync_dir:{}", root.display()),
            ]
        );

        let _ = fs::remove_dir_all(&root);
    }

    // spec: specs/ap/run.md#R88
    #[test]
    fn pc_r88_create_dir_synced_retry_syncs_parent_after_failure() {
        let root = std::env::temp_dir().join(format!(
            "ap-mkdir-retry-{}",
            new_session_id(&crate::host::Host).unwrap()
        ));
        fs::create_dir_all(&root).unwrap();
        let target = root.join("pc-patches");
        let err = create_dir_synced_with(
            &target,
            |p| fs::DirBuilder::new().mode(0o700).create(p),
            |_| Err(std::io::Error::other("injected parent sync failure")),
        );
        assert!(err.is_err());
        assert!(
            !target.exists(),
            "empty directory created before parent sync failure must be removed"
        );

        let synced = std::cell::RefCell::new(Vec::new());
        create_dir_synced_with(
            &target,
            |p| fs::DirBuilder::new().mode(0o700).create(p),
            |p| {
                synced.borrow_mut().push(p.to_path_buf());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            *synced.borrow(),
            vec![root.clone()],
            "retry must sync the parent entry"
        );
        let _ = fs::remove_dir_all(&root);
    }

    // spec: specs/ap/run.md#R88
    #[test]
    fn pc_r88_patch_fetch_twice_returns_same_bytes_and_removes_tree_mark() {
        let work = std::env::temp_dir().join(format!(
            "ap-patch-stays-{}",
            new_session_id(&crate::host::Host).unwrap()
        ));
        let egress = work.join("egress");
        let locks = work.join("locks");
        fs::create_dir_all(&egress).unwrap();
        fs::create_dir_all(&locks).unwrap();
        let key = "0123456789abcdef";
        let nonce = "11111111-2222-3333-4444-555555555555";
        let patch = b"diff --git a/a.txt b/a.txt\n";
        let patch_file = egress.join(format!("{nonce}.patch"));
        let restarted = egress.join(format!("{nonce}.patch.restarted"));
        let tree_mark = locks.join(format!("{key}.tree"));
        fs::write(&patch_file, patch).unwrap();
        fs::write(&restarted, b"1\n").unwrap();
        fs::write(
            &tree_mark,
            format!("{nonce} 0000000000000000000000000000000000000000 boot-1\n"),
        )
        .unwrap();
        let script = format!("{MAKE_PATCH}{PATCH_FETCH}");
        let max = PATCH_MAX.to_string();
        let run_once = || {
            std::process::Command::new("bash")
                .args([
                    "-c",
                    &script,
                    "ap-stage-patch",
                    work.to_str().unwrap(),
                    key,
                    nonce,
                    &max,
                ])
                .output()
                .unwrap()
        };
        let first = run_once();
        assert!(
            first.status.success(),
            "first fetch failed: {}",
            String::from_utf8_lossy(&first.stderr)
        );
        assert!(!tree_mark.exists(), "<key>.tree must be removed");
        assert!(patch_file.exists(), "patch must stay for 30-day sweep");
        assert!(restarted.exists(), ".restarted must stay for 30-day sweep");
        let second = run_once();
        assert!(
            second.status.success(),
            "second fetch failed: {}",
            String::from_utf8_lossy(&second.stderr)
        );
        assert_eq!(first.stdout, second.stdout);
        let mut want = format!("patch {} after_restart\n", patch.len()).into_bytes();
        want.extend_from_slice(patch);
        assert_eq!(first.stdout, want);
        assert!(!tree_mark.exists(), "<key>.tree must remain gone");
        let _ = fs::remove_dir_all(&work);
    }

    // spec: specs/ap/run.md#R88
    #[test]
    fn pc_r88_collect_settles_file_before_unlock() {
        struct GoneStub(String);
        impl System for GoneStub {
            fn call(
                &mut self,
                program: &str,
                args: &[String],
                _input: &Value,
                _ms: u64,
            ) -> crate::host::Answer {
                assert_eq!(program, "systemctl");
                assert_eq!(args.first().map(String::as_str), Some("is-active"));
                Ok(crate::host::Reply {
                    success: true,
                    exit: Some(0),
                    bytes: b"inactive\n".to_vec(),
                    stdout: b"inactive\n".to_vec(),
                })
            }
            fn call_limit(
                &mut self,
                _program: &str,
                _args: &[String],
                _input: &Value,
                _ms: u64,
                _out_limit: u64,
            ) -> crate::host::Answer {
                Ok(crate::host::Reply {
                    success: true,
                    exit: Some(0),
                    bytes: b"none\n".to_vec(),
                    stdout: b"none\n".to_vec(),
                })
            }
            fn launch(
                &mut self,
                _argv: &[String],
                _env: &[(String, String)],
                _cwd: &str,
                _files: [File; 3],
            ) -> std::io::Result<std::process::Child> {
                unreachable!()
            }
            fn units(&self) -> bool {
                true
            }
            fn policy_file(&self) -> Option<PathBuf> {
                None
            }
            fn environment(&self) -> Vec<(String, String)> {
                vec![("AP_EGRESS_LOG".into(), self.0.clone())]
            }
        }
        let dir = std::env::temp_dir().join(format!(
            "ap-owed-order-{}",
            new_session_id(&crate::host::Host).unwrap()
        ));
        let patches = dir.join("pc-patches");
        fs::create_dir_all(&patches).unwrap();
        let debt = patches.join("n1.json");
        let stages = Stages {
            ssh: "u@h".into(),
            work: "/w".into(),
        };
        let key = "0123456789abcdef";
        let out = dir.join("out.md");
        let text = json!({
            "out": out,
            "unit": "u1.scope",
            "nonce": "n1",
            "key": key,
            "ssh": stages.ssh,
            "work": stages.work,
        });
        fs::write(&debt, text.to_string()).unwrap();
        let probe = File::open(&debt).unwrap();
        let order = std::cell::RefCell::new(Vec::new());
        let mut stub = GoneStub(dir.join("egress.jsonl").display().to_string());
        let collected = collect_for_with(&mut stub, &stages, key, |owed| {
            let err = probe
                .try_lock()
                .expect_err("collect_for must still hold lock when calling Owed::settle");
            assert!(matches!(err, std::fs::TryLockError::WouldBlock), "{err:?}");
            owed.settle_with(
                |p| {
                    let err = probe
                        .try_lock()
                        .expect_err("lock must stay held until debt file is removed");
                    assert!(matches!(err, std::fs::TryLockError::WouldBlock), "{err:?}");
                    order.borrow_mut().push("remove");
                    fs::remove_file(p).unwrap();
                },
                |f| {
                    assert!(
                        !debt.exists(),
                        "debt file must be removed before lock is released"
                    );
                    order.borrow_mut().push("unlock");
                    f.unlock().unwrap();
                },
            );
        });
        assert!(!collected.owed);
        assert_eq!(*order.borrow(), vec!["remove", "unlock"]);
        assert!(!debt.exists());
        probe
            .try_lock()
            .expect("lock must be released after settle");
        let _ = fs::remove_dir_all(&dir);
    }

    // spec: specs/ap/run.md#R88
    #[test]
    fn pc_r88_collect_exit_rule_stops_on_255_and_skips_on_1() {
        struct ExitStub {
            egress_log: String,
            first_exit: i32,
            fetched: Vec<String>,
        }
        impl System for ExitStub {
            fn call(
                &mut self,
                program: &str,
                args: &[String],
                _input: &Value,
                _ms: u64,
            ) -> crate::host::Answer {
                assert_eq!(program, "systemctl");
                assert_eq!(args.first().map(String::as_str), Some("is-active"));
                Ok(crate::host::Reply {
                    success: true,
                    exit: Some(0),
                    bytes: b"inactive\n".to_vec(),
                    stdout: b"inactive\n".to_vec(),
                })
            }
            fn call_limit(
                &mut self,
                _program: &str,
                args: &[String],
                _input: &Value,
                _ms: u64,
                _out_limit: u64,
            ) -> crate::host::Answer {
                let text = args.join(" ");
                let key = if text.contains("0123456789abcdef") {
                    "0123456789abcdef"
                } else {
                    "fedcba9876543210"
                };
                self.fetched.push(key.to_owned());
                if key == "0123456789abcdef" {
                    Ok(crate::host::Reply {
                        success: false,
                        exit: Some(self.first_exit),
                        bytes: Vec::new(),
                        stdout: Vec::new(),
                    })
                } else {
                    Ok(crate::host::Reply {
                        success: true,
                        exit: Some(0),
                        bytes: b"none\n".to_vec(),
                        stdout: b"none\n".to_vec(),
                    })
                }
            }
            fn launch(
                &mut self,
                _argv: &[String],
                _env: &[(String, String)],
                _cwd: &str,
                _files: [File; 3],
            ) -> std::io::Result<std::process::Child> {
                unreachable!()
            }
            fn units(&self) -> bool {
                true
            }
            fn policy_file(&self) -> Option<PathBuf> {
                None
            }
            fn environment(&self) -> Vec<(String, String)> {
                vec![("AP_EGRESS_LOG".into(), self.egress_log.clone())]
            }
        }
        let stages = Stages {
            ssh: "u@h".into(),
            work: "/w".into(),
        };
        let key1 = "0123456789abcdef";
        let key2 = "fedcba9876543210";
        for (first_exit, expect_fetched, expect_debt2_exists) in [
            (1, vec![key1.to_owned(), key2.to_owned()], false),
            (255, vec![key1.to_owned()], true),
        ] {
            let dir = std::env::temp_dir().join(format!(
                "ap-exit-rule-{first_exit}-{}",
                new_session_id(&crate::host::Host).unwrap()
            ));
            let patches = dir.join("pc-patches");
            fs::create_dir_all(&patches).unwrap();
            let debt1 = patches.join("0001.json");
            let debt2 = patches.join("0002.json");
            for (debt, nonce, key, out_name, unit) in [
                (&debt1, "0001", key1, "out1.md", "u1.scope"),
                (&debt2, "0002", key2, "out2.md", "u2.scope"),
            ] {
                let text = json!({
                    "out": dir.join(out_name),
                    "unit": unit,
                    "nonce": nonce,
                    "key": key,
                    "ssh": stages.ssh,
                    "work": stages.work,
                });
                fs::write(debt, text.to_string()).unwrap();
            }
            let mut stub = ExitStub {
                egress_log: dir.join("egress.jsonl").display().to_string(),
                first_exit,
                fetched: Vec::new(),
            };
            let collected = collect_for(&mut stub, &stages, key1);
            assert!(collected.owed, "exit {first_exit}: key1 must stay owed");
            assert!(debt1.exists(), "exit {first_exit}: debt1 must stay");
            assert_eq!(stub.fetched, expect_fetched, "exit {first_exit}");
            assert_eq!(
                debt2.exists(),
                expect_debt2_exists,
                "exit {first_exit}: debt2"
            );
            let _ = fs::remove_dir_all(&dir);
        }
    }
}
