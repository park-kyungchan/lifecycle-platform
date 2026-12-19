# Names on this host

## 1. Long and short names

| Area | Long | Short |
| --- | --- | --- |
| Lifecycle (`ap`, `engine/`, `host/`) | `lifecycle-platform` | `ap`; engine: `ont` |
| Academy | `academy-platform` | `edu` (`edu-academy-*`) |
| Whole-host / Memory | — | `ws` / `mem` |

Never use `agent-`, `ontology-`, `workspace-`, or `academy/` as task scopes or branch prefixes.

## 2. Patterns

- Repo: `<word>-platform` (or `<platform>-<module>`) under `$AP_WORKSPACE_ROOT/platforms/` (`/root/workspace/platforms/`).
- Crate/binary/MCP: `<short>-<role>` or `<short>-<domain>-<role>` or `<short>` (tool: `<server>_<object>_<verb>`).
- Task dir & worktree: `<scope>-<topic>` (`ap`, `ont`, `edu`, `ws`, `mem`; no date); `work/<scope>-<topic>/wt/<repo>/`.
- Branch: `<short>/<topic>` (or `<short>/<topic>-<YYYYMMDD>`).
- Docs: `docs/designs/<topic>.md` (legacy `DESIGN-<topic>.md`), `TASK-<id>.md`, `REPORT-<id>.md`, `REVIEW-<what>.md`.
- Skill: lower-case hyphenated, no date. Installed: `/usr/local/bin/<bin>`, `/var/lib/<long>/`.
- Workspace top dirs: `platforms`, `work`, `external`, `tools`, `scratch`, `archive`, `private`, `projects`.

## 3. Legacy exceptions

Keep existing closed dirs, archived repos, third-party tools, and (until explicitly migrated) `academy_operations` MCP server, `/etc/agent-platform`, `/var/lib/agent-platform`, `/var/lib/ontology-platform`. Never copy exceptions for new names.
