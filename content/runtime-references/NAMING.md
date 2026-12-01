# Names on this host

Read when naming a repository, crate, binary, MCP server/tool, task directory, branch, or design/task file.

## 1. Long and short name

Each platform has one long name (GitHub repo, checkout, installed dirs) and one short name (crates, binaries, task scopes, branch prefixes, MCP servers/tools):

| Area | Long name | Short name |
| --- | --- | --- |
| Lifecycle platform (`ap`, `engine/`, `host/`) | `lifecycle-platform` | `ap`; engine crates/CLI: `ont` |
| Academy platform | `academy-platform` | `edu` (`academy` is the teaching domain inside `edu`: `edu-academy-*`) |
| Whole-host work | — | `ws` |
| Long-term memory work | — | `mem` |

Do not use `agent-`, `ontology-`, `workspace-`, or `academy/` as task scopes or branch prefixes.

## 2. Pattern per kind

| Kind | Pattern |
| --- | --- |
| Repo & checkout | `<word>-platform` (or `<platform>-<module>`) under `$AP_WORKSPACE_ROOT/platforms/` (default `/home/palantirkc/platforms/`) |
| Crate & dir | `<short>-<role>` or `<short>-<domain>-<role>` |
| Binary / MCP server | Crate name or `<short>` (MCP tool: `<server>_<object>_<verb>` or `<server>_<verb>`) |
| Task dir & worktree | `<scope>-<topic>` (`ap`, `ont`, `edu`, `ws`, `mem`; no date); worktree `work/<scope>-<topic>/wt/<repo>/` |
| Branch | `<short>/<topic>` (or `<short>/<topic>-<YYYYMMDD>`) |
| Design & task docs | Repo-versioned design: `docs/designs/<topic>.md` (legacy task dir: `DESIGN-<topic>.md`); task packets/reports: `TASK-<id>.md`, `REPORT-<id>.md`, `REVIEW-<what>.md` |
| Shared skill | Lower-case hyphenated, no date |
| Workspace top-level dirs | `platforms`, `work`, `external`, `tools`, `scratch`, `archive`, `private`, `projects` |
| Installed first-party | `/usr/local/bin/<binary>`, state under `/var/lib/<long name>/` |

## 3. Names that break a pattern

- Closed task dirs, archived repos, and third-party tools keep their existing names.
- Known legacy names kept until explicitly migrated: `academy_operations` MCP server, `/etc/agent-platform`, `/var/lib/agent-platform`, `/var/lib/ontology-platform`. Never copy exceptions for new names.
