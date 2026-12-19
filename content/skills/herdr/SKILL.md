---
name: herdr
description: Herdr pane and agent control from a genuine Herdr caller (HERDR_ENV=1): the caller check, the safety rules and the five common calls; delegation needs task authority.
---

# Herdr

Verify `HERDR_ENV=1` (`test "${HERDR_ENV:-}" = 1`) in the actual caller first (a tool shell can differ from the user's pane; reuse a trusted explicit pane identity, never infer it from a process name). Outside Herdr, say so, control nothing, and continue unrelated work. Syntax authority: `herdr --help` and `herdr <group>` (never bare `herdr`; mutating subcommands execute with defaults). Parse IDs from JSON responses only and re-read IDs after layout changes.

## Safety rules

- Close only workspaces, tabs, panes, or sessions you created unless asked. Never run `herdr server stop` from an active session unless the user explicitly intends to stop the server and its pane processes, and never kill the main Herdr process; a missing method is not permission to stop/upgrade.
- Always pass `--no-focus` for background work; target `--current`, explicit pane ID, or unique live name (never another client's focus).
- Use `--trust-repository` only after user verifies the repo (never a routine retry). Control/delegate only with task authority; Lead gives each worker its own tab.
- Pane, agent, and stored session are distinct identities. Inspect foreground before input (read access is not permission to prompt another agent; a title or kind label proves no native recognition); `idle`/`done` settles no background effect; timeout != undelivered prompt (read state before re-sending).

## Five common calls

| Call | Form |
| --- | --- |
| List | `herdr pane list [--workspace <id>]`; `herdr agent list` |
| Read | `herdr pane read <pane> --source recent-unwrapped --lines 120`; `herdr agent read <target> --source recent-unwrapped --lines 120` |
| Send | `herdr agent prompt <target> <text> --wait --timeout 120000`; `herdr pane run <pane> <cmd>` |
| Open | `herdr tab create --cwd <wt> --label <name> --no-focus` (or `pane split --current --direction right --cwd <path> --no-focus`), then `herdr agent start <name> --kind <kind> --pane <pane>` |
| Close | `herdr tab close <tab_id>` (after reading and reconciling output) |

Verify outputs/effects per [lead](../lead/SKILL.md) (section "Your own limits"). Details (remote IDs, waits, keys, layout, machines, recovery): [native-control.md](references/native-control.md).
