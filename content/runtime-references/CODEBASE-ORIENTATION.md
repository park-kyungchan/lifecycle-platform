# The host as one codebase: areas, repositories, crates, state

Read when locating which repository, crate, task, or service owns a fact. Map only — verify live state from Git, services, or `ap status` before acting. Naming: `NAMING.md`. Build/delivery: `BUILD-AND-DELIVERY.md`.

## 1. Areas

| Area | Owns | Repo | Installed |
| --- | --- | --- | --- |
| Engine | Ontology objects, observations, actions, criteria, roles, views | `lifecycle-platform` `engine/` | `/usr/local/bin/ont`, `/var/lib/ontology-platform/`, `ont-serve.service` |
| Domain | Academy teaching reads/writes, lesson workflow, teacher records, Academy MCP | `academy-platform` | Section 4 |
| Harness | `ap` CLI, shared `content/`, `work` schema, evals, delivery | `lifecycle-platform` | `/usr/local/bin/ap`, `/root/.agents/`, `/var/lib/agent-platform/`, `ap-deliver.timer` |
| Host config | Policy file, recorded host copies, system Git config | `lifecycle-platform` `host/` | `/etc/agent-platform/policy.json`, `/etc/gitconfig` |

The engine knows no domain; domains and the harness use it via their own schemas. Legacy paths (`/etc/agent-platform`, `/var/lib/agent-platform`, `/var/lib/ontology-platform`) stay unchanged.

## 2. Repositories and crates

Workspace root defaults to `/root/workspace` (`AP_WORKSPACE_ROOT` overrides in `ap`). Main checkouts (`platforms/<repo>/`) can lag `origin/main`: read via `git -C /root/workspace/platforms/<repo> show origin/main:<path>` (after `fetch -q origin`) or a task worktree (`work/<scope>-<topic>/wt/<repo>/`), and edit only in a worktree.

| Repo | Directory / crate | Role | Start at |
| --- | --- | --- | --- |
| `lifecycle-platform` | `crates/ap` | `ap` CLI: `unit`, `run`, `gate`, `review`, `deliver`, `orchestrate`, `request`, `intent`, `status`, `work`, `watch`, `check`, `measure`, `policy`, `fn`, `hook`, `version` | `README.md` (by section), `src/` |
| | `content/` | Source of `/root/.agents/` (`AGENTS.md`, `runtime-references/`, `skills/`, `SHA256SUMS`) | `content/README.md` |
| | `ontology/` | `work.schema.json` (13 core object types active; `work.schema.json` expands to 20 object types with Agent Stack/Apollo/Eval: `agent_session`, `session_event`, `automation_rule`, `disposition`, `check_run`, `release_plan`, `eval_run`) | `ontology/README.md` |
| | `evals/` | Engineering, intake, Lead, ontology, routing, and lesson-replay suites; `readout.py` | `evals/README.md` |
| | `deploy/` | Timers (`ap-deliver`, `ap-watch`, `ap-work` 5-min fallback, `ap-orchestrate` 5-min fallback, `ap-measure-sessions` hourly, `ont-backup`) + `ont-serve.service` + `deliver.json` + `roles.json` | `deploy/README.md` |
| | `engine/` | Ontology workspace (`ont-core`, `ont-sql` per-domain WAL store, `ont`, `ont-gen`), specs, installer | `engine/README.md` |
| | `host/`, `github/` | Policy/Git config (`host/`); repo rulesets/settings (`github/`) | `host/README.md`, `github/README.md` |
| | `specs/`, `ci/`, `scripts/` | Contracts (`specs/ap/`, `specs/content/`), `./check` scripts, installers, host helpers (`ap-batch-claude`, `ap-batch-vertex`, `ap-drive`, `ap-store-archive`, `ap-storage-check`) | `map.json` |
| `academy-platform` | `crates/edu-academy-{core,memory,ontology,sources,teacher}`, `crates/edu` | Polyglot (`p04-03`): Rust domain/workflow/memory/sources/CLI + Bun/TS `modules/academy-workbench/` + Python helpers | `src/lib.rs`, `modules/academy-workbench/README.md` |
| | `content/skills/` | `academy-lesson-day`, `academy-dailyrecord-authoring`, `academy-prestudy-review`, `academy-counseling` | Each `SKILL.md` |
| Custody repos | `/root/workspace/projects/` | `bible-commentary-station`, `daniel-prayer-operations`, `park-kyungchan.github.io` | Open only when task names it |

## 3. Tasks and plans

| Looking for | Entry |
| --- | --- |
| Live work state (requests, intents, units, runs, findings, holds, principles) | `ap status --sql-brief` / `--brief` in task dir; `ONTOLOGY-USE.md` |
| Task working directory & scratch | `/root/workspace/work/<scope>-<topic>/` (`work` store is primary; `STATE.md` scratch/legacy only) |
| Repo-versioned designs | `docs/designs/<topic>.md` in owning repo (legacy: `DESIGN-<topic>.md` in task dir) |
| Academy lessons | `/root/workspace/work/edu-lessons/STATE.md` |
| Directory naming & archives | `NAMING.md`; recovery only at `/root/workspace/archive/INDEX.md` (no live rule) |

## 4. Services and state on the host

| Thing | Location | Owner |
| --- | --- | --- |
| Ontology SQL store | `/var/lib/ontology-platform/ont/v2/` (`work.sqlite`, `academy_memory.sqlite`, per-domain WAL + `backup/`, via `ont` only) | `lifecycle-platform` `engine/` |
| Active timers & daemons | `ap-deliver.timer`, `ap-watch.timer`, `ap-work.timer` (5m fallback), `ap-orchestrate.timer` (5m fallback), `ap-measure-sessions.timer` (hourly `:50 UTC`), `ont-backup.timer`, `ont-serve.service` | `lifecycle-platform` `deploy/README.md` |
| Academy MCP (`academy_operations`) | `/root/.local/share/academy-mcp-host-20261106/` (`release.json`) | `academy-platform` / lesson task |
| Installed shared instructions | `/root/.agents/` (`AGENTS.md`, `runtime-references/`, `skills/`) | `lifecycle-platform` `content/` |
| Delivery state | `/etc/agent-platform/deliver.json`, `/var/lib/agent-platform/deliver/` | `lifecycle-platform` `deploy/README.md` |
| Cargo build lock | `/var/lib/agent-platform/build.lock` | `BUILD-AND-DELIVERY.md` section 2 |

## 5. External tools

Third-party tools under `/root/workspace/tools/`, pinned sources under `/root/workspace/external/` (read-only), design corpus `/root/workspace/external/reference-docs/` (`OFFICIAL-DOCS.md` section 4).

- **REA** (`/root/workspace/tools/rea`, `node scripts/rea.mjs mcp` when `dist/` exists) + **Ghidra** (`/root/workspace/tools/ghidra_12.1.4_PUBLIC` via `GHIDRA_INSTALL_DIR`): static analysis allowed when named by task; building/registering needs task authority; dynamic attach/capture needs explicit user word each time.

## 6. Searching

- Search the named repo/task with `git grep` or `grep` — never scan the whole host.
- Exclude private custody (`edu-cached-records`, `edu-private-records`, student/exam data) unless named by task.
- Never delete a task dir without verifying recovery copy and consumers (`AGENTS.md` section 5).
