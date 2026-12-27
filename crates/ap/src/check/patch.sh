# The patch of an author's tree on the PC (specs/ap/run.md R84, R88), one text for its two makers: the PC's
# side of a stage (stage.sh, which reads it from the payload) and the fetch of a patch (run/pc.rs).
# make_patch <repo> <tree> <commit> <a directory it makes for itself> <the patch's file>: the binary diff
# of the tree against the commit it was sent, new and deleted files included, made with an index and an
# object directory of its own (the repository's objects only read as an alternate), so that nothing of it
# writes a ref, a pack, an object, an index or a lock of the key's repository. At most 8 MiB and one byte
# of it are kept (mode 0600); the byte more says that it is over the bound. Its directory goes with it.
make_patch() (
  repo=$1 tree=$2 head=$3 made=$4 patch=$5
  g() { git --git-dir="$repo" --work-tree="$tree" -c core.hooksPath=/dev/null -c gc.auto=0 -c maintenance.auto=false "$@"; }
  export GIT_INDEX_FILE=$made/index GIT_OBJECT_DIRECTORY=$made/objects GIT_ALTERNATE_OBJECT_DIRECTORIES=$repo/objects
  export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
  umask 077
  mkdir -- "$made" "$made/objects" || exit 1
  trap 'rm -rf -- "$made"' EXIT
  if [ -f "$repo/index" ] && [ ! -L "$repo/index" ]; then
    cp -- "$repo/index" "$made/index" && g read-tree -m "$head" || exit 1
  else
    g read-tree "$head" || exit 1
  fi
  cd -- "$tree" && g add -A || exit 1
  g diff --cached --binary --full-index --no-renames --no-ext-diff --no-textconv --no-color \
    --src-prefix=a/ --dst-prefix=b/ "$head" -- | head -c 8388609 > "$made/out"
  rc=${PIPESTATUS[0]}
  size=$(wc -c < "$made/out") || exit 1
  [ "$rc" -eq 0 ] || [ "$size" -gt 8388608 ] || exit 1
  sync -- "$made/out" || exit 1
  mv -- "$made/out" "$patch" || exit 1
  sync -- "$(dirname -- "$patch")" || exit 1
) </dev/null >/dev/null 2>&1
