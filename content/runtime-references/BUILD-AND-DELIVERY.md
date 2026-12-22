# Building, checking, and delivering a change

Read when building/testing, opening PRs, merging, installing, or editing `content/`. Commands show mechanisms, not authority.

## 1. Change lifecycle

`worktree (origin/main)` -> `ap check <wt>` -> `push (draft until ap check passes)` -> `CI rust` -> `fresh review on CI-green head` -> `merge (origin/main)` -> `install + readback` -> `new session loads`.

## 2. Building and checking (`ap check`)

Run checks and Cargo via `ap check <worktree>` (`specs/ap/check.md`), never bare `./check` or raw VPS `cargo`:

- Whole check: `ap check <worktree> --timeout 2700` (gates PC via `ont fn sql_check_host <<< '{"parameters":{"host":"pc"}}'`, else queues on `/var/lib/agent-platform/build.lock`).
- Scoped: `ap check <worktree> -- ./check <mode>` or `ap check <worktree> -- cargo test --locked -p ap --test <suite>` (`lifecycle-platform`: `content`, `python`, `lint`, `test`, `engine`; `academy-platform`: `python`, `typescript`, `rust`).
- Bare `./check` is only for non-GitHub repos (or inside `ap check`); stops below 10,240 MiB free (`disk_floor@check`). Never wrap `ap check`, `./check`, `install-ap.sh`, or `install-ont.sh` in `flock`.
- Non-GitHub Cargo fallback: `flock /var/lib/agent-platform/build.lock env CARGO_TARGET_DIR="<target>" CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo <args>`.
- Keep task `CARGO_TARGET_DIR` (never main `target/`); never delete lock, target root, or Cargo cache; keep `rust-toolchain.toml`.

## 3. CI

`.github/workflows/rust.yml` runs parallel jobs feeding required check `rust`:
- `lifecycle-platform`: `python`, `lint` (or `content` on docs-only), `test` (skipped docs-only), `engine` (when `engine/` changes) -> `rust`.
- `academy-platform`: `python`, `typescript`, `cargo` -> `rust` (runs on ready PRs and `main`; skipped on drafts).
Never edit workflows, checks, or rulesets to force a PR (`CONCURRENT-WORK.md` section 1). On failure, read `gh run view <run> --log-failed` and push a new commit.

## 4. Pull request, review, and merge

- Never force-push. Verify `gh pr view <pr> --json headRefOid` and `gh pr checks <pr> --required`; merge via `ap merge request < request.json` (`specs/ap/merge.md`) or `gh pr merge <pr> --repo <owner/repo> --merge --match-head-commit <head>`.
- Read all review threads; only owner resolves. Post-merge: `git -C <main> fetch origin`, remove only your merged worktree (no `--force`) and branch.
- Rulesets require `lead-review` beside `rust`. `plain` merges on verifier accept; `contract` auto-approves unless guarded (`specs/ap/unit-run.md` R46–R48); guarded heads and `effect` wait for Lead `ap unit approve`/`reject`.

## 5. Installing and Four-Facts readback

Install only from a clean merged commit with rollback handles ready. Keep SSH host-key checking and the Tailscale boundary.

| Target | Install | Readback |
| --- | --- | --- |
| `ont` engine | `bash <wt>/scripts/install-ont.sh install <commit>` (`check`, `rollback`) | `ont --version` = commit; `install-ont.sh check`; live read; `ont index` |
| `ap`, `content/`, `deploy/` | `ap deliver` (`crates/ap/README.md`, "Delivery") via Lead (`by`, `reason`, or `rollback: true`) or `ap-deliver.timer`; plan via `ap deliver plan <<< '{"product":"ap","spoke":"vps","to_commit":"<commit>"}'` (evaluates Apollo constraints and health probes) | `/var/lib/agent-platform/deliver/last.json`; `ont render <<< '{"view":"installs"}'`; `ap --version` (a source key: the commit is `target_commit` of `deploy-state.json` beside `last.json`); `sha256sum -c` of `content/SHA256SUMS` in `/root/.agents`; fresh-session load record (`CLI-RUNTIMES.md` section 3) |
| `academy-platform` | `scripts/deliver-host.sh [--root <dir>] [--cache <dir>] [--no-build] \| --undo` | Binary `--version` and owner readback (`CODEBASE-ORIENTATION.md` section 4) |

Verify all four facts: `merged` (`origin/main`), `installed` (host manifest/digest = the merged commit being delivered, `specs/ap/deliver.md`), `loaded` (fresh-session startup record), `used` (named action-log run). Running sessions keep prior instructions and reconnect `ont` MCP after engine upgrades. Read target state before retrying uncertain installs.

## 6. Changing shared instructions (`content/`)

1. Edit `lifecycle-platform` `content/` only (never only `/root/.agents/`).
2. One home per fact (`lead` skill section 4); no volatile values in always-loaded text (`specs/content/agents-file.md`).
3. Regenerate `content/SHA256SUMS` (sorted relative paths).
4. Run `python3 -I -B ci/check-content.py` and `ap check <worktree> -- ./check content`.
5. Deliver with fresh reviewer at >= writer tier; Lead behavior changes pass `evals/README.md`.
