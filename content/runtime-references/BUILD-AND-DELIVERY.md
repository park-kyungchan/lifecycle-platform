# Building, checking and delivering a change

Read when building/testing on this host, pushing a branch, managing a PR, merging, installing a merged change, or editing shared instructions. Commands show mechanisms, not authority (which comes from the unit page or task state).

## 1. The stages of one change

Each stage is a separate fact with its own evidence:

| Stage | Where | Evidence |
| --- | --- | --- |
| Edit | Task worktree `work/<scope>-<topic>/wt/<repo>/` on branch from `origin/main` (`NAMING.md` section 2) | `git status` and diff vs base |
| Host check | Repo `./check` (or packet checks) under build lock (section 2) | Observed check output |
| Push | GitHub branch; one PR per unit (draft until host check passes) | `gh pr view <pr> --json headRefOid,isDraft` |
| CI check | Job `rust` on pushed head (section 3) | `gh pr checks <pr> --required` |
| Review | Fresh reviewer/verifier on CI-green head (`lead/references/judging.md`) | Findings naming that head |
| Merge | `origin/main` | Merge commit (section 4) |
| Install | Host | Readback (section 5) |
| Load | New session after install | Session record (`CLI-RUNTIMES.md` section 3) |

## 2. Building on the host

One Cargo build/test runs at a time under `/var/lib/agent-platform/build.lock`.

- In `lifecycle-platform` and `academy-platform`, run `./check` bare from the worktree root: it acquires the lock, sets resource caps, and stops below 10,240 MiB free (`disk_floor@check`). Never wrap `./check`, `scripts/install-ap.sh`, or `scripts/install-ont.sh` in `flock` (self-deadlock). In `lifecycle-platform`, `./check content` skips Rust builds.
- Any standalone Cargo command takes the lock:

```sh
flock /var/lib/agent-platform/build.lock env \
  CARGO_TARGET_DIR="<target root>" CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 \
  CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 \
  cargo <arguments>
```

- Use the exact `CARGO_TARGET_DIR` named by the unit/task (never a main checkout's `target/`); ask Lead if none is named for standalone Cargo commands.
- Check `df -BM --output=avail /` while holding the lock; wait if another build holds it — never delete the lock, target root, or Cargo cache.
- Keep each repo's pinned `rust-toolchain.toml`. Remove synthetic test roots once accepted and no process holds them open.
- Before pushing, run `./check` (or `cargo fmt --all -- --check` + `cargo clippy --workspace --all-targets --locked -- -D warnings` where no `./check` exists).

## 3. What CI runs

`lifecycle-platform` and `academy-platform` run `.github/workflows/rust.yml` (required check `rust` on PRs and pushes to `main`), executing `./check`: `cargo fmt`, `cargo clippy -D warnings`, `cargo test`, plus repo-specific checks (`lifecycle-platform`: content, spec-trace, schema-use, host, Python suites, `engine/` when changed; `academy-platform`: Rust + Bun/TypeScript/Python checks). Doc-only PRs in `lifecycle-platform` run `./check content`.

- Push complete packets, not every commit. Never edit workflow files, required checks, or rulesets to force a PR through (`CONCURRENT-WORK.md` section 1).
- On failure: read `gh run view <run> --log-failed`, fix in worktree, push a new commit; never rerun unchanged.

## 4. Pull request, review and merge

- Never force-push or rewrite a pushed branch; repairs are new commits.
- Reviews bind to one head SHA: print review head beside `gh pr view <pr> --json headRefOid`, verify `gh pr checks <pr> --required`, and merge with `gh pr merge <pr> --repo <owner/repo> --merge --match-head-commit <reviewed head>`.
- Read every page of GitHub review threads; only the designated owner resolves them.
- Post-merge: `git -C <main checkout> fetch origin` (only `merge --ff-only` when clean); remove only your own merged worktree (no `--force`) and branch.
- Rulesets require `lead-review` beside `rust` (`ap unit run` posts it at merge, never a worker). `plain` units merge on verifier accept; `contract` units auto-approve under policy unless touching guarded paths (`specs/ap/unit-run.md` R46–R48); guarded heads and `effect` units wait for Lead `ap unit approve` / `reject`. Commit, push, merge, and install each require task authority.

## 5. Installing and reading back

Install only from a clean merged commit, never a branch; keep previous binaries/bytes and know the rollback command first.

| Target | Install | Readback |
| --- | --- | --- |
| `ont` engine | `bash <checkout>/scripts/install-ont.sh install <commit>` (`check`, `rollback`) | `ont --version` = commit; `install-ont.sh check`; live read; `ont index` |
| `ap`, shared `content/`, `deploy/` units | `ap deliver` (`crates/ap/README.md`, "Delivery") via Lead call (`by`, `reason`) or `ap-deliver.timer`; retires deleted `deploy/` units and restarts `ont-serve.service`; rollback via `rollback: true`. Manual `scripts/install-{ap,content}.sh` only for README repairs with timer stopped (`deploy/README.md`) | `/var/lib/agent-platform/deliver/last.json`; newest `installs` view row (`ont render`); `ap --version` = commit; `sha256sum -c` of `content/SHA256SUMS` in `/root/.agents`; new session shows text |
| Academy skills/MCP | Own owners and holds (`CODEBASE-ORIENTATION.md` section 4) | Owner readback |

Running sessions keep prior loaded instructions and reconnect `ont` MCP after engine upgrades. On uncertain install, read target state before retrying.

## 6. Changing shared instructions, references or skills

1. Edit source in `lifecycle-platform` `content/` (skill sources: `CLI-RUNTIMES.md` section 7); never edit only `/root/.agents/`.
2. One home per fact (`lead` skill section 4); no changing values in always-loaded text (`specs/content/agents-file.md`).
3. Update `content/SHA256SUMS` for every added, removed, or modified owned file.
4. Run `python3 -I -B ci/check-content.py`.
5. Deliver via sections 3–5 with a fresh reviewer at >= writer tier.
6. Changes shaping Lead decisions/speech are gated by the eval suites (`evals/README.md`, "The Lead suite").
