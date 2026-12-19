# Herdr

Herdr groups terminals into workspaces (`w1`), tabs (`w1:t1`), and panes (`w1:p1`), tracks live coding agents, and exposes the session via `herdr`.

## 1. Caller check and CLI discovery

Verify you are inside a Herdr-managed pane before issuing any control command:

```bash
test "${HERDR_ENV:-}" = 1
```

If this fails, state you are outside Herdr and stop; never inspect or control the focused session from outside.

The installed binary is the syntax authority:

```bash
herdr --help
herdr <group>   # agent | pane | workspace | tab | worktree | terminal | notification | integration | session | machine
```

Never run bare `herdr` (launches TUI) or probe mutating subcommands by omitting args (e.g., `herdr workspace create` executes with defaults). Most commands return JSON; read IDs and state from JSON responses, never predict them.

## 2. Primitives, IDs, and caller context

- **Pane** commands control shells, tests, servers, I/O. **Agent** commands control the recognized agent occupying a pane (`idle`, `working`, `blocked`, `done`, `unknown`), accepting a unique live name (`[a-z][a-z0-9_-]{0,31}`) or its hosting pane ID (never terminal IDs or bare kind labels).
- `agent start` needs an existing shell pane at its prompt; it never creates or moves layout.
- Live identity follows the occupant until exit/release/replacement; Ctrl+Z keeps identity while that process lives, not foreground status—inspect before sending input.
- `idle`/`done` do not guarantee absence of unrecognized dialogs; Antigravity can appear `idle` while background tasks/subagents run. `blocked` = recognized approval/question UI; `unknown` = unclassified (not done).
- Closed tab/pane IDs are not reused; `pane move` to another workspace assigns a new pane ID (`.result.move_result.pane.pane_id`—do not keep `.previous_pane_id`).
- Caller env vars: `$HERDR_WORKSPACE_ID`, `$HERDR_TAB_ID`, `$HERDR_PANE_ID`. Prefer `--current` for calling pane (`pane split` defaults to `$HERDR_PANE_ID`, else UI-focused pane).

Discover live state:

```bash
herdr workspace list
herdr tab list --workspace "$HERDR_WORKSPACE_ID"
herdr pane current --current
herdr pane list --workspace "$HERDR_WORKSPACE_ID"
herdr agent list
```

Ontology cross-check for tracked sessions: `ont search <<< '{"object_type":"agent_session","limit":50}'` (`work.object_agent_session`).

## 3. Remote SSH machines

IDs and names are per-server. Selecting a machine in TUI does not retarget commands. Pass the same global prefix on discovery and every subsequent call (enabled profile ID or unique case-sensitive label; never combine with `--session` or `--remote`):

```bash
herdr --machine <label-or-id> agent list
herdr --machine <label-or-id> pane list
herdr --machine <label-or-id> agent prompt <remote-agent-name> "Reply with status." --wait --timeout 120000
```

- Inherited local IDs and `--current` do not apply remotely. Remote server must already run an API-compatible version (no auto-install/start/fallback to Local).
- Remote worktree paths must be absolute, `~`, or start with `~/`; plugin link paths must be absolute.
- `herdr machine list [--json]` lists saved profiles (not panes); `herdr machine status [<label-or-id>] --json` diagnoses failures. Change profiles only when asked. `herdr machine reconnect` requires user SSH auth in terminal; do not run it for them. Never approve incompatible-server replacement without user consent.
- Connection failure != unapplied mutation; inspect remote state before retrying.

## 4. Start and coordinate an agent

Follow assigned TASK/STATE topology and worktree first. An assigned Lead uses [lead](../../lead/SKILL.md) (one tab per worker, disjoint write set); do not replace an assigned tab/worktree with a sibling in the caller's checkout (default sibling only when topology is unspecified). See [Context Governance](../../../runtime-references/CONTEXT-GOVERNANCE.md) for isolation and [report](../../report/SKILL.md) for user output; do not copy their protocols or infer delegation authority from these links.

For an authorized sibling split only:

```bash
herdr pane layout --pane "$HERDR_PANE_ID"
herdr pane split --current --direction right --cwd "$PWD" --no-focus   # use down if narrow/tall
herdr agent start <name> --kind <kind> --pane <pane-id> [-- <agent-args...>]
```

Read `.result.pane.pane_id` from `pane split`; inspect supported kinds via `herdr agent`. `agent start` waits up to 30s until ready; `agent_not_ready` means blocked at startup—wait until idle before prompting.

Submit a bounded handoff (goal, canonical paths, branch/base/candidate, allowed files/effects, checks, expected output):

```bash
herdr agent prompt <name> "<bounded prompt>" --wait --timeout 120000
herdr agent wait <name> --until blocked --timeout 120000   # state-specific only
herdr agent send-keys <name> esc                           # or ctrl+c; validated before write
herdr agent get <name>
herdr agent read <name> --source recent-unwrapped --lines 120
```

- `agent prompt` sends bracketed paste + Enter; rejects blocked agents with `agent_blocked` (`CONCURRENT-WORK.md` section 5).
- `--wait` requires observed `working`/`blocked` activity within 5s from non-working state (`agent_prompt_stalled` otherwise) and waits for settled `idle`/`done`/`blocked` (don't repeat defaults in `--until`). Without `--timeout`, wait is indefinite.
- Wait tracks lifecycle, not individual turns. On timeout/stall/blocked, inspect `agent get`/`read` before deciding; never blindly re-submit.

## 5. Run ordinary commands in another pane

```bash
herdr pane split --current --direction right --cwd "$PWD" --no-focus
herdr pane run <pane-id> "just test"
herdr pane wait-output <pane-id> --match "test result" --timeout 120000   # or --regex <pattern>
herdr pane read <pane-id> --source recent-unwrapped --lines 120
```

`pane run` acknowledges queueing, not execution; wait for shell prompt before retrying. `pane wait-output` checks the current snapshot immediately. Read sources: `visible`, `recent`, `recent-unwrapped` (preferred for logs), `detection`, optional `--format ansi`. Alternate-screen rows skip scrollback; if a larger read still misses a completed response, ask the agent to write Markdown in a temp dir and reply with the path (fallback only).

## 6. Result, closure, and safety rules

Reconcile outputs, processes, and uncertain effects per [lead](../../lead/SKILL.md) (section "Your own limits"); do not import another transcript. DONE/idle/submission ack are signals to inspect, not proof.

- Always pass `--no-focus` for background work unless asked to switch context.
- Target `--current`, explicit pane ID, or unique live name—never another client's focus.
- Parse IDs from JSON; never derive from sidebar order or examples.
- Never close workspaces, tabs, panes, or sessions you did not create unless asked. Ordinary CLI/API closes do not inherit the TUI's last-pane confirmation. Never add `workspace close --group` (which also closes linked worktree workspaces) to bypass `workspace_group_close_required`.
- Use `--trust-repository` only after user verifies the repository (not a routine retry for a failed worktree command).
- Check `herdr status` on client/server version drift; never stop/upgrade the server to fix a missing method, never run `herdr server stop` from an active session without explicit user intent, and never kill the main Herdr process. Use named test sessions for experiments.
- Exit codes: `1` = JSON server error on stderr, `2` = CLI syntax error.
