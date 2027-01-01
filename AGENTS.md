# Working in lifecycle-platform

The whole and the table of facts (who alone decides each fact, and where it lives): `docs/designs/lifecycle.md`; read it before a change that reaches beyond one component. Then start at `map.json` (components, entries, specs, tests) and `README.md`. This repo holds `ap`, shared CLI instructions (`content/`), `ap` contracts (`specs/ap/`), the Ontology engine (`engine/`), host config (`host/`), and their checks.

## The check

Run through `ap check <worktree>` before pushing (`specs/ap/check.md`); it routes `./check` (or any Cargo command after `--`) to the PC check host through a bounded FIFO slot queue (default `max_slots=3`, `cargo_jobs=6`) when configured and admitted, waits for a busy PC within a bound, then uses the cloud host, and else ends 75 `not run`: no command falls back to this host (`--here` runs one here, on `/var/lib/agent-platform/build.lock` and giving way to a delivery; never run bare `./check` when `ap check` is available, but for `./check quick`, and never wrap `ap check` or `./check` in `flock`):

- `./check quick`, before every push and on this host too (about 15 seconds, no cargo): wraps the specifications, runs the static checks and the list tests, and notes the green tree, for which the push hook asks (`specs/ap/check.md` R54).
- `ap check <worktree> -- ./check touched`, once before the push when Rust or a test changed: clippy, then the test files the diff changes (R55).
- `ap check <worktree> --timeout 2700`: full suite (`check: ok`); CI `rust` requires `python`, `lint`, `test`, `engine`.
- `ap check <worktree> -- ./check content`: Python and shell steps, no Rust build (`check: ok (content)`); enough for `content/` or doc edits.
- `ap check <worktree> -- ./check python`: Python checks and `ci/test_*.py` tests (CI job `python`).
- `ap check <worktree> -- ./check lint`: shell steps, `rustfmt`, `clippy` (CI job `lint`).
- `ap check <worktree> -- ./check engine`: `engine/` spec trace, `rustfmt`, `clippy`, workspace tests, `test-install-ont.sh` (CI job `engine` on `engine/` edits, or inside `./check` when `engine/` had to be built).
- `ap check <worktree> -- ./check test`: Rust tests, rehearsal, engine-backed `run`/`measure`/eval suites, `test-deliver.sh` (CI job `test`).
- `ap check <worktree> -- cargo test --locked -p ap --test <suite>`: targeted Cargo check under the same placement and profile.

## The command `ap`

Active verbs (`ap --help`): `version`, `run`, `gate`, `review`, `deliver`, `request`, `intent`, `status`, `explain`, `policy`, `watch`, `check`, `fn`, `hook`, `door`, `measure`, `evolve`, `merge`. Documented in `crates/ap/README.md` and `specs/ap/`; `ap explain --here deliver R83` prints one rule, `ap explain <code>` a refusal. Keeps no registry of what Git, GitHub, Herdr, or the filesystem already list; grows only for a named domain use.

## Contracts you can break

| Contract | Source & check | Relied on by |
| --- | --- | --- |
| `ontology/work.schema.json` | `ontology/README.md` (`nonempty_text` vs `<parameter>_empty`), `ont schema check`, `ontology/rehearsal.sh`, `ontology/try` (its table in the pull request, `specs/ap/ci.md` R16), `specs/ap/roles.md` R2 grants | `ap`, store readers |
| `engine/` Git tree id | `specs/ap/deliver.md` R66; `engine/` changes need passing `ontology/rehearsal.sh` and PR answer shapes | `ap`, `ontology/rehearsal.sh` |
| `content/` | Sorted SHA-256 manifest computed from the Git tree of `content/` (or `content/SHA256SUMS` on older commits); `ci/check-content.py` | Every CLI loading `/root/.agents/` |
| `github/` rulesets & settings | `github/repositories.json`, `ruleset-main-checks.json`, `ruleset-main-pull-request.json`, `ruleset-tags.json`; `github/apply` | Named repos, `./check` |
| `map.json` component map | `ci/check-map.py` across all coverage roots (`crates/`, `ci/`, `content/`, `deploy/`, `engine/`, `evals/`, `github/`, `host/`, `ontology/`, `scripts/`, `specs/`, `.github/`, root files) | `scoped.py`, `./check` |
| `host/` host configuration | `host/README.md`, `host/etc/agent-platform/policy.json`, recorded copies, system Git config (`specs/ap/deliver.md` R71–R74) | `ap run`, `ap policy check`, `ap watch` |

Update `map.json` in the same PR when adding, removing, renaming, or shortening coverage-root files. Never edit `/root/.agents/`.

## Rules & pull requests

- Work only in a task Git worktree on a branch from `origin/main`, never in a main checkout.
- No credentials and no student/private data anywhere; fixtures are synthetic.
- One PR per unit (plan + proof); never force-push (repairs are new commits).
- Required check: `rust`; required status: `lead-review` (`REVIEW.md`). `ap deliver` installs `ap`, `content/`, `engine/`, `host/etc/`, and `deploy/` after merge (`merged` != `installed`).

## The engine (`engine/`)

Generic Ontology engine (`engine/README.md`, `engine-*` in `map.json`), built from `engine/` of the same commit (`engine/rust-toolchain.toml`, `engine/scripts/install-ont.sh`). The live `work` and `corpus` data are in PostgreSQL 17; `ont-sql` is the SQLite store core used by directory stores, tests and the rehearsal (`ont scenario` runs only there; `ontology/try <candidate schema file>` tries a schema change on a PostgreSQL copy of the live data). Used by CLIs (`ont`, `ont mcp`), `ap`, and domain crates (`ont`, `ont-core`, `ont-sql`, `ont-gen`). Contracts (`engine/specs/ont/`): schema language, JSON/MCP shapes, store format (`store-sql.md`), crate APIs. No daemon, scheduler, second action log, or domain parser (`ont serve` is the tailnet listener exception).

## Why Rust

Real effects, authoritative state, and host CLIs use typed Rust so wiring bugs fail at compile time while spec-holding tests and `./check` hold behavior. Shell stays for installers and moving probes.
