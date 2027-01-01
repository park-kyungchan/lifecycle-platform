# The question of `ap run` about one launch on the PC (specs/ap/run.md R95), run as `bash -c` through
# `tailscale ssh`. Arguments: <work> <nonce> <offset, or - for none>. It takes no lock, writes nothing and
# ends nothing. Its first line is `done <exit> <bytes of the stream>` where the launch's `.exit` is,
# `lives <bytes>` while the PC's side named in `side` runs (that number, that start time, that boot), and
# `gone` where neither holds. After the first two come the stream's bytes from the offset, at most 1 MiB.
work=$1 nonce=$2 from=$3
case $work in /*) ;; *) exit 2 ;; esac
case $nonce in '' | *[!0-9a-f-]*) exit 2 ;; esac
case $from in -) ;; '' | *[!0-9]*) exit 2 ;; esac
stream=$work/egress/$nonce.stream
line=
finished() {
  local rc size rest f=$work/egress/$nonce.exit
  [ -f "$f" ] && [ ! -L "$f" ] && IFS=' ' read -r rc size rest < "$f" || return 1
  case $rc:$size:$rest in :* | *::* | *[!0-9:]*) return 1 ;; esac
  line="done $rc $size"
}
lives() {
  local pid began boot now s size f=$work/tmp/$nonce/side
  local -a st
  { [ -f "$f" ] && [ ! -L "$f" ] && IFS=' ' read -r pid began boot < "$f"; } 2>/dev/null || return 1
  case $pid:$began in :* | *: | *[!0-9:]*) return 1 ;; esac
  read -r now 2>/dev/null < /proc/sys/kernel/random/boot_id || now=-
  [ "$boot" = "$now" ] || return 1
  { IFS= read -r s < "/proc/$pid/stat"; } 2>/dev/null || return 1
  IFS=' ' read -r -a st <<< "${s##*) }"
  [ "${st[0]-}" != Z ] && [ "${st[19]-}" = "$began" ] || return 1
  size=0
  if [ -f "$stream" ] && [ ! -L "$stream" ]; then size=$(wc -c < "$stream") || size=0; fi
  line="lives ${size//[!0-9]/}"
}
# The exit once more after the process was not found: the side may have ended between the two looks.
finished || lives || finished || { echo gone; exit 0; }
printf '%s\n' "$line"
if [ "$from" != - ] && [ -f "$stream" ] && [ ! -L "$stream" ]; then
  tail -c "+$((10#$from + 1))" -- "$stream" | head -c 1048576
fi
exit 0
