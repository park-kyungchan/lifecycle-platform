# Building, checking and delivering a change

Read when building/testing on this host, pushing a branch, managing a PR, merging, installing a merged change, or editing shared instructions. Commands show mechanisms, not authority (which comes from the unit page or task state).

## 1. The stages of one change

| Stage | Where | Evidence |
| --- | --- | --- |
| Edit | Task worktree `work/<scope>-<topic>/wt/<repo>/` on branch from `origin/main` (`NAMING.md` section 2) | `git status`, diff vs base |
| Host check | `ap check <worktree>` (or `ap check <worktree> -- ./check <mode>`, section 2) | Observed check output |
| Push | GitHub branch; one PR per unit (draft until host check passes) | `gh pr view <pr> --json headRefOid,isDraft` |
| CI check | Job `rust` on pushed head (section 3) | `gh pr checks <pr> --required` |
| Review | Fresh reviewer/verifier on CI-green head (`lead/references/judging.md`) | Findings naming that head |
| Merge | `origin/main` | Merge commit (section 4) |
| Install | Host | Readback (section 5) |
| Load | New session after install | Session record (`CLI-RUNTIMES.md` section 3) |

## 2. Building and checking a worktree

Every stage and session runs checks and Cargo commands via `ap check <worktree>` (`specs/ap/check.md`), never bare `./check` or direct `cargo` on the 2-vCPU host:

- Whole check: `ap check <worktree> --timeout 2700` (defaults to `./check`). Routes to the PC check host when `hosts.pc` is configured, synced, and free; else queues on `/var/lib/agent-platform/build.lock` with the standard Cargo profile env.
- Scoped modes / Cargo: pass after `--`, e.g. `ap check <worktree> -- ./check <mode>` or `ap check <worktree> -- cargo test --locked -p ap --test <suite>`:
  - `lifecycle-platform`: `./check`, `content` (Python + shell, no Rust), `python`, `lint` (shell + `rustfmt` + `clippy`), `test`, `engine`.
  - `academy-platform`: `./check`, `python` (no lock), `typescript` (`bun` + `tsc`, no lock), `rust` (`fmt`, `clippy`, `i6`, Cargo tests).
- Bare `./check` is only for repos without a GitHub `origin` (or inside `ap check`): it takes `build.lock`, caps jobs/threads, and stops below 10,240 MiB free (`disk_floor@check`). Never wrap `ap check`, `./check`, `install-ap.sh`, or `install-ont.sh` in `flock` (self-deadlock).
- Non-GitHub standalone Cargo fallback: `flock /var/lib/agent-platform/build.lock env CARGO_TARGET_DIR="<target>" CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo <args>`.
- Use the unit/task `CARGO_TARGET_DIR` (never a main checkout's `target/`); never delete the lock, target root, or Cargo cache; keep pinned `rust-toolchain.toml`.

## 3. What CI runs

`lifecycle-platform` and `academy-platform` run `.github/workflows/rust.yml` with parallel jobs feeding aggregate required check `rust`:

- `lifecycle-platform`: `python` (`./check python`), `lint` (`./check lint`, or `./check content` on docs-only PRs), `test` (`./check test`, skipped on docs-only), `engine` (`./check engine` when `engine/` changed) -> `rust`.
- `academy-platform`: scope-gated parallel `python` (`./check python`), `typescript` (`./check typescript`), `cargo` (`./check rust`) -> `rust` (runs on ready PRs and `main`; skipped on drafts).
- Never edit workflows, checks, or rulesets to force a PR (`CONCURRENT-WORK.md` section 1). On failure, read `gh run view <run> --log-failed`, push a new commit; never rerun unchanged.

## 4. Pull request, review and merge

- Never force-push; repairs are new commits. Bind reviews to one head SHA: verify `gh pr view <pr> --json headRefOid` and `gh pr checks <pr> --required`, then `gh pr merge <pr> --repo <owner/repo> --merge --match-head-commit <reviewed head>`.
- Read all review threads; only the designated owner resolves them. Post-merge: `git -C <main checkout> fetch origin`, remove only your own merged worktree (no `--force`) and branch.
- Rulesets require `lead-review` beside `rust` (`ap unit run` posts it at merge). `plain` units merge on verifier accept; `contract` units auto-approve unless touching guarded paths (`specs/ap/unit-run.md` R46–R48); guarded heads and `effect` units wait for Lead `ap unit approve` / `reject`.

## 5. Installing and reading back

Install only from a clean merged commit; keep rollback handles ready first.

| Target | Install | Readback |
| --- | --- | --- |
| `ont` engine | `bash <checkout>/scripts/install-ont.sh install <commit>` (`check`, `rollback`) | `ont --version` = commit; `install-ont.sh check`; live read; `ont index` |
| `ap`, `content/`, `deploy/` | `ap deliver` (`crates/ap/README.md`, "Delivery") via Lead (`by`, `reason`, or `rollback: true`) or `ap-deliver.timer`; `ap deliver plan` evaluates Apollo constraints (`DiskFloor`, `ManualSuppression`, `AutoSuppression`, `SchemaCompat`, `ProductDependency`), spoke posture (`Connected`/`Intermittent`/`Detached`), optional `GoogleCloudHook`, and `HealthGate`/`AutoRecall` probes | `/var/lib/agent-platform/deliver/last.json`; `installs` view (`ont render`); `ap --version`; `sha256sum -c` of `content/SHA256SUMS` in `/root/.agents`; new session loads text |
| `academy-platform` host bins | `scripts/deliver-host.sh [--root <dir>] [--cache <dir>] [--no-build] \| --undo` (atomic install of `edu`, `edu-academy-memory`, optional Bun cache refill, 10,240 MiB floor) | Binary `--version` and owner readback (`CODEBASE-ORIENTATION.md` section 4) |

Running sessions keep prior instructions and reconnect `ont` MCP after engine upgrades. Read target state before retrying uncertain installs.

## 6. Changing shared instructions, references or skills

1. Edit source in `lifecycle-platform` `content/` (skill sources: `CLI-RUNTIMES.md` section 7); never edit only `/root/.agents/`.
2. One home per fact (`lead` skill section 4); no changing values in always-loaded text (`specs/content/agents-file.md`).
3. Regenerate `content/SHA256SUMS` (sorted relative paths) for every added, removed, or modified owned file.
4. Run `python3 -I -B ci/check-content.py` and `ap check <worktree> -- ./check content`.
5. Deliver via sections 3–5 with a fresh reviewer at >= writer tier; changes shaping Lead behavior are gated by `evals/README.md`.
