# The scope of a change: `crates/ap/src/check/scoped.py`, the tests a diff needs and no more

Purpose: a stage that changed a few files runs the tests of what it changed, not the whole suite (`specs/ap/door.md` R17 refuses a whole-suite command to a stage). `scoped.py` reads the diff of a worktree, finds the components of `map.json` the changed paths belong to, and runs each of their tests once. A path no component with tests holds is never a pass and never a whole suite: it is named and the script ends. Every clause of this file is a draft until the unit that writes `scoped.py` and the components' tests drops the tag.

## Requirements

- R1 [draft]: The diff. `python3 -I -B crates/ap/src/check/scoped.py`, run in a worktree (its working directory), takes the diff of the working tree, untracked files included, against `merge-base(origin/main, HEAD)`: the paths added, modified, deleted and renamed (both paths of a rename), each once. With no `origin/main` (or no merge base) the script exits 2 with the code `scope_no_base` on standard error as its first word, and runs nothing: never an empty diff taken in its place. A diff with no changed path runs nothing and exits 0.
- R2 [draft]: The mapping. Each changed path meets the most specific component of `map.json` (the longest entry of its `paths` that the path is or lies under), and the tests of that component run once for the whole diff, whatever the number of paths that meet it: Rust test files of the component's `tests` (`crates/<crate>/tests/<name>.rs`) as one command a crate, `cargo test --locked -p <crate> --test <a> --test <b> ...`, the test names in the order of the component list and each once; Python tests as `python3 -I -B -m unittest <module>`, one command a module; and, for a changed spec file (`specs/**/*.md`), also the tests that cite it (`spec: <file>#R<n>`, `ci/check-spec-trace.py`'s citation) of any component, each run once under the same forms. A path whose most specific component has no `tests` runs no test for that component and is judged by R3.
- R3 [draft]: What runs without a component test. A changed path under `content/`, under `docs/` or under `specs/` runs `./check content` once; a changed path under `engine/` runs `./check engine` once. These paths are mapped by that command and are never `scope_unmapped`. A changed path that meets no component with tests, and is none of those, makes the script exit 3 with the code `scope_unmapped` as the first word of standard error, followed by the paths, one a line, sorted: never a pass, and never a whole suite run in its place. The script names every unmapped path before it runs any command, and runs no command when one is unmapped.
- R4 [draft]: The commands and the exit. Each command is printed on standard output as one line, `scope: <command>`, before it runs, and the commands run in the order of R2's, then R3's. The script's exit is the first non-zero exit of a command (the commands after it still run and are judged, so the output holds every failure), and 0 when every command exits 0. Every command runs as its words, without a shell, in the worktree.
- R5 [draft]: The approval packet. The approval packet of a unit (`specs/ap/unit-run.md#R64`) names a diff that changes `crates/ap/src/check/scoped.py`, or that removes a test from the `tests` of a component of `map.json`, since either makes the scoped run weaker without any test failing.

## Interface

`python3 -I -B crates/ap/src/check/scoped.py`, no argument, run in the worktree; exit 0, the first non-zero exit of a command, 2 (`scope_no_base`) or 3 (`scope_unmapped`).

## Not included

- The script, the tests of the components of `map.json` and the tags: unit `upt-a1-scope`.
- The refusal of a whole-suite command (`specs/ap/door.md` R15 to R17) and the same refusal by `ap check`, the PC wrapper and `./check` (`specs/ap/check.md`).
- A whole suite in place of an unmapped path, a cache of a test result, a second run of a test for a second path.
