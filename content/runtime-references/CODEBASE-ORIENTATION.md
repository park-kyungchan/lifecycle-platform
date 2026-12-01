# The host as one codebase: areas, repositories, crates, state

Read when locating which repository, crate, task, or service owns a fact. Map only — verify live state from Git, services, or `ap status` before acting. Naming: `NAMING.md`. Build/delivery: `BUILD-AND-DELIVERY.md`.

## 1. Areas

| Area | Owns | Repo | Installed |
| --- | --- | --- | --- |
| Engine | Ontology objects, observations, actions, criteria, roles, views | `lifecycle-platform` `engine/` | `/usr/local/bin/ont`, `/var/lib/ontology-platform/`, `ont-serve.service` |
| Domain | Academy teaching reads/writes, lesson workflow, teacher records, Academy MCP | `academy-platform` | Section 4 |
| Harness | `ap` CLI, shared `content/`, `work` schema, evals, delivery | `lifecycle-platform` | `/usr/local/bin/ap`, `/root/.agents/`, `/var/lib/agent-platform/`, `ap-deliver.timer` |
| Host config | Policy file, recorded host copies, system Git config | `lifecycle-platform` `host/` | `/etc/agent-platform/policy.json`, `/etc/gitconfig` |

The engine knows no domain; domains and the harness use it through their own schemas. Legacy installed directory names (`/etc/agent-platform`, `/var/lib/agent-platform`, `/var/lib/ontology-platform`) stay unchanged.

## 2. Repositories and crates

Workspace root defaults to `/home/palantirkc` (`AP_WORKSPACE_ROOT` overrides it in `ap`). Main checkouts live under `platforms/<repo>/` and can lag `origin/main`: always read via `git -C /home/palantirkc/platforms/<repo> show origin/main:<path>` (after `fetch -q origin`) or a task worktree (`work/<scope>-<topic>/wt/<repo>/`), and edit only in a worktree.

| Repo | Directory / crate | Role | Start at |
| --- | --- | --- | --- |
| `lifecycle-platform` | `crates/ap` | `ap` CLI: `unit`, `run`, `gate`, `review`, `deliver`, `request`, `intent`, `status`, `work`, `watch`, `check`, `measure`, `policy`, `fn`, `hook`, `version` | `README.md` (by section), `src/` |
| | `content/` | Source of `/root/.agents/` (`AGENTS.md`, `runtime-references/`, `skills/`, `SHA256SUMS`) | `content/README.md` |
| | `ontology/` | `work.schema.json` (13 active object types: requests, intents, criteria, units, runs, reviews, findings, holds, principles, installs, hosts, etc.) | `ontology/README.md` |
| | `evals/` | Engineering, intake, Lead, ontology, routing, and lesson-replay suites; `readout.py` | `evals/README.md` |
| | `deploy/` | 4 active systemd timers (`ap-deliver`, `ap-watch`, `ap-work`, `ont-backup`) + `ont-serve.service` + `deliver.json` + `roles.json` | `deploy/README.md` |
| | `engine/` | Ontology workspace (`ont-core`, `ont-store`, `ont`, `ont-gen`), specs, installer | `engine/README.md` |
| | `host/`, `github/` | Policy/Git config (`host/`); repo rulesets/settings (`github/`) | `host/README.md`, `github/README.md` |
| | `specs/`, `ci/`, `scripts/` | Contracts (`specs/ap/`, `specs/content/`), `./check` scripts, installers | `map.json` |
| `academy-platform` | `crates/edu-academy-{core,sources,teacher,mcp}` | Polyglot (`p04-03`): Rust domain/workflow/sources/MCP + Bun/TypeScript `modules/academy-workbench/` + Python helpers | `src/lib.rs`, `modules/academy-workbench/README.md` |
| | `content/skills/` | `academy-lesson-day`, `academy-dailyrecord-authoring`, `academy-prestudy-review` | Each `SKILL.md` |
| Custody repos | `/home/palantirkc/projects/` | `bible-commentary-station`, `daniel-prayer-operations`, `park-kyungchan.github.io` | Open only when task names it |

## 3. Tasks and plans

| Looking for | Entry |
| --- | --- |
| Live work state (requests, intents, units, runs, findings, holds, principles) | `ap status --brief` in task dir; `ONTOLOGY-USE.md` |
| Task working directory & scratch | `/home/palantirkc/work/<scope>-<topic>/` (`STATE.md` if present) |
| Repo-versioned designs | `docs/designs/<topic>.md` in owning repo (legacy: `DESIGN-<topic>.md` in task dir) |
| Academy lessons | `/home/palantirkc/work/edu-lessons/STATE.md` |
| Directory naming & archives | `NAMING.md`; recovery only at `/home/palantirkc/archive/INDEX.md` (carries no live rule) |

## 4. Services and state on the host

| Thing | Location | Owner |
| --- | --- | --- |
| Ontology store | `/var/lib/ontology-platform/ont/ontology.sqlite` + `backup/` (via `ont` only) | `lifecycle-platform` `engine/` |
| Active timers & daemons | `ap-deliver.timer`, `ap-watch.timer`, `ap-work.timer`, `ont-backup.timer`, `ont-serve.service` | `lifecycle-platform` `deploy/README.md` |
| Academy MCP (`academy_operations`) | `/root/.local/share/academy-mcp-host-20261106/` (`release.json`) | `academy-platform` / lesson task |
| Installed shared instructions | `/root/.agents/` (`AGENTS.md`, `runtime-references/`, `skills/`) | `lifecycle-platform` `content/` |
| Delivery state | `/etc/agent-platform/deliver.json`, `/var/lib/agent-platform/deliver/` | `lifecycle-platform` `deploy/README.md` |
| Cargo build lock | `/var/lib/agent-platform/build.lock` | `BUILD-AND-DELIVERY.md` section 2 |

## 5. External tools

Third-party tools live under `/home/palantirkc/tools/`, pinned sources under `/home/palantirkc/external/` (read-only). Design corpus: `/home/palantirkc/external/reference-docs/` (`OFFICIAL-DOCS.md` section 4).

- **REA** (`/home/palantirkc/tools/rea`, `node scripts/rea.mjs mcp` when `dist/` exists) + **Ghidra** (`/home/palantirkc/tools/ghidra_12.1.4_PUBLIC` via `GHIDRA_INSTALL_DIR`): static analysis allowed when named by task; building/registering needs task authority; dynamic attach/capture needs explicit user word each time.

## 6. Searching

- Search the named repo/task with `git grep` or `grep` — never scan the whole host.
- Exclude private custody (`edu-cached-records`, `edu-private-records`, student/exam data) unless named by the task.
- Never delete a task dir without verifying recovery copy and consumers (`AGENTS.md` section 5).
