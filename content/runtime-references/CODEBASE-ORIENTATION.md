# Host codebase map

Locate which repository, crate, service, or store owns a fact. Map only — verify live state via `ap status --brief`, `ont`, Git, or services before acting. Naming: `NAMING.md`. Delivery: `BUILD-AND-DELIVERY.md`.

## 1. Areas

| Area | Owns | Repo | Installed |
| --- | --- | --- | --- |
| Engine | Ontology objects, actions, criteria, roles, views | `lifecycle-platform` `engine/` | `/usr/local/bin/ont`, `/var/lib/ontology-platform/`, `ont-serve.service` |
| Domain | Academy workflow, memory, sources, MCP | `academy-platform` | Section 4 |
| Harness | `ap` CLI, shared `content/`, `work` schema, evals, delivery | `lifecycle-platform` | `/usr/local/bin/ap`, `/root/.agents/`, `/var/lib/agent-platform/` |
| Host config | Policy and system Git config | `lifecycle-platform` `host/` | `/etc/agent-platform/policy.json`, `/etc/gitconfig` |

The engine knows no domain. Legacy paths (`/etc/agent-platform`, `/var/lib/agent-platform`, `/var/lib/ontology-platform`) stay unchanged.

## 2. Repositories and crates

Workspace root: `/root/workspace` (`AP_WORKSPACE_ROOT` overrides in `ap`). Main checkouts (`platforms/<repo>/`) can lag `origin/main`: read via `git -C /root/workspace/platforms/<repo> show origin/main:<path>` after `fetch -q origin`, or in a worktree (`work/<scope>-<topic>/wt/<repo>/`). Edit only in a worktree.

- `lifecycle-platform`:
  - `crates/ap` — `ap` CLI (`crates/ap/README.md` by section).
  - `content/` — source of `/root/.agents/` (`content/README.md`).
  - `ontology/work.schema.json` — `work` domain schema (`ont describe <<< '{"domain":"work"}'`).
  - `engine/` — `ont-core`, `ont-sql`, `ont`, `ont-gen` (`engine/README.md`).
  - `deploy/`, `host/`, `github/` — timers, `ont-serve.service`, `deliver.json`, `roles.json`, policy, rulesets.
  - `evals/`, `specs/`, `ci/`, `scripts/` — suites, EARS specs, `./check`, `ap-batch-vertex`, `ap-batch-claude`, `ap-drive`, `ap-archive`, `ap-adhoc-run`.
- `academy-platform`: Rust `crates/edu*` + Bun/TS `modules/academy-workbench/` + `content/skills/` (4 Academy skills).
- Custody repos (`/root/workspace/projects/`): open only when named by the task.

## 3. Live state entries

- Orientation: `ap status --brief` in task dir (`--sql-brief` for the whole host).
- Forest sweep: `ont fn sql_forest_brief <<< '{}'` (and `/root/.agents/skills/forest-keeper/scripts/fk-sweep.py`).
- Host capacity/holds: `ont fn sql_check_host <<< '{"parameters":{"host":"pc"}}'` (advisory lookup only).
- Task dir & scratch: `/root/workspace/work/<scope>-<topic>/` (`work` store is primary; `STATE.md` scratch/legacy only). Designs: `docs/designs/<topic>.md`.
- Academy lessons: `/root/workspace/work/edu-lessons/STATE.md`. Archives: `/root/workspace/archive/INDEX.md` (recovery only).

## 4. Services and host state

- Ontology store: see `ONTOLOGY-USE.md` (via `ont` only).
- Timers/daemons: `ap-deliver.timer`, `ap-watch.timer`, `ap-work.timer`, `ap-orchestrate.timer`, `ap-measure-sessions.timer`, `ont-backup.timer`, `ont-serve.service`.
- Installed instructions/delivery: `/root/.agents/`, `/etc/agent-platform/deliver.json`, `/var/lib/agent-platform/deliver/`, `/var/lib/agent-platform/build.lock`.
- Academy MCP: `/root/.local/share/academy-mcp-host-20261106/release.json`.
- External tools: `/root/workspace/tools/` (`rea`, `ghidra_12.2_PUBLIC`), `/root/workspace/external/` (pinned read-only), design corpus `/root/workspace/external/reference-docs/` (`OFFICIAL-DOCS.md` section 4). Static analysis only when named by task; building/registering needs task authority; dynamic attach/capture needs explicit user word each time.

## 5. Searching

Search the named repo/task with `git grep` or `grep` (never scan the whole host). Exclude private custody (`edu-cached-records`, `edu-private-records`, student/exam data) unless named. Never delete a task dir without verifying recovery copy and consumers (`AGENTS.md` section 5).
