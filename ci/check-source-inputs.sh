#!/usr/bin/env bash
# The list crates/ap/source-inputs is complete (specs/ap/deliver.md R87). `ap` is checked by Cargo in a repository
# that holds only the listed paths of HEAD, so a file the build reads and the list lacks fails here, before a host
# keeps an old `ap` for a changed source. Cargo passes over an absent .cargo or rust-toolchain.toml, so the list is
# searched for these two.
# Run by ./check after clippy, whose build of the dependencies it uses; ONT_BIN is the engine ci/engine.sh chose.
set -euo pipefail
cd "$(dirname "$0")/.."
for path in .cargo rust-toolchain.toml; do
  grep -qx -- "$path" crates/ap/source-inputs || { echo "source_input_missing@check: $path" >&2; exit 1; }
done
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
mapfile -t inputs < crates/ap/source-inputs
tree=$(mktemp -d)
trap 'rm -rf -- "$tree"' EXIT
git archive HEAD -- "${inputs[@]}" | tar -x -C "$tree"
git -C "$tree" init -q
git -C "$tree" add -A -f
git -C "$tree" -c user.name=check -c user.email=check@example.invalid -c commit.gpgsign=false commit -q --no-verify -m inputs
cd "$tree"
cargo check --locked -p ap || { echo "source_inputs_incomplete@check: ap does not build from crates/ap/source-inputs alone" >&2; exit 1; }
