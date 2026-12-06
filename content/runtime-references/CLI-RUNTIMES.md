# The coding CLIs on this host: files, commands and what a session loads

Read when starting, running headless, resuming, or configuring Claude Code (`claude`), Antigravity (`agy`), Grok Build (`grok`) or Codex (`codex`), registering MCP servers, or verifying what a session loaded. Commands show mechanisms, not permission (which comes from task authority).

Sections: 1 files per CLI; 2 start and resume; 3 session records; 4 compaction; 5 MCP; 6 hooks; 7 skills; 8 private memory; 9 stages; 10 Claude Code headless; 11 Antigravity headless; 12 Claude Code code mode; 13 Grok Build and Codex headless.

## 1. Files per CLI

| CLI | Instruction pointer | Custom MCP config | Skills directory |
| --- | --- | --- | --- |
| Claude Code | `~/.claude/CLAUDE.md` (`@` import) | `~/.claude.json` / `mcpServers` | `~/.claude/skills/` (symlinks to `/root/.agents/skills/*`) |
| Antigravity | `~/.gemini/AGENTS.md`, `~/.gemini/GEMINI.md` (symlinks) | `~/.gemini/config/mcp_config.json` / `mcpServers` | `~/.gemini/config/skills/` (symlinks to `/root/.agents/skills/*`) |
| Grok Build | `~/.grok/AGENTS.md` (symlink) | `~/.grok/config.toml` / `[mcp_servers.<name>]` | `/root/.agents/skills/`, read natively |
| Codex | `~/.codex/AGENTS.md` (symlink) | `~/.codex/config.toml` / `[mcp_servers.<name>]` | `~/.agents/skills/`, read natively |

Every pointer resolves to `/root/.agents/AGENTS.md`. Repair broken pointers rather than pasting instructions or copying files.

Grok Build and Codex are present only where `command -v grok` or `command -v codex` answers; their rows come from official docs, verified only in a session of your own (`grok inspect`; `/status`). Grok also reads Claude Code's files, so a fact can load twice.

## 2. Start, run without a terminal UI, resume

| CLI | Interactive | Headless | Resume exact session |
| --- | --- | --- | --- |
| Claude Code | `claude --model <model> --effort <effort>` | `claude --print <prompt>` (section 10; stage: `ap run`, section 9) | `claude --print --resume <session-id> <prompt>` |
| Antigravity | `agy --model <model>` | `agy --print <prompt> --output-format stream-json` (section 11) | `agy --print <prompt> --conversation <id>` |
| Grok Build | `grok --model <model> --effort <effort>` | `grok -p <prompt> --output-format streaming-json` (section 13) | `grok -p <prompt> --resume <session-id>` |
| Codex | `codex --model <model>` | `codex exec "<prompt>" --json` (section 13) | `codex exec resume <session-id>` |

- Resume by exact session/conversation ID, never `--last`; re-read task limits after resuming.
- Neutral session env precedence for `ap`: `--session` > `AP_SESSION_ID` > `CLAUDE_CODE_SESSION_ID` / `AGY_CONVERSATION_ID`. Grok: pass `--session`.
- Pass `--timeout` below the CLI's foreground command limit (e.g., `BASH_MAX_TIMEOUT_MS`) to `ap status --wait <intent>`.
- Check `<cli> --help` on unknown flags; update a CLI only with its own updater and task authority; inspecting help or config never lifts a store hold (`ap status --text`).

## 3. What a session loads, and how to check it

"Loaded" means the session's own record shows the text:

| CLI | Session record | Key limits |
| --- | --- | --- |
| Claude Code | `~/.claude/projects/<cwd-dashes>/<session-id>.jsonl` (or `$CLAUDE_CONFIG_DIR/projects/<cwd-dashes>/<session-id>.jsonl`) | Subagents may omit project files; excluding ToolSearch loads all MCP schemas |
| Antigravity | `~/.gemini/antigravity-cli/conversations/<conversation-id>.db` (and `brain/<id>/.system_generated/logs/transcript.jsonl`) | Native rule include is `@[label](path)`; bare `@filename` is a reference only |

A skill's listing, body read and application are distinct; child agents inherit no parent-activated skills. Config edits affect new sessions only; verify in a new session of your own.

## 4. Context compaction

Target compaction window is a task decision; verify effective values rather than assuming config took effect.

| CLI | Native control |
| --- | --- |
| Claude Code | Window: `/autocompact <size>` (saved per model), `autoCompactWindow` in `~/.claude/settings.json`, or `--autocompact <tokens>` for one launch; `CLAUDE_CODE_AUTO_COMPACT_WINDOW` overrides all three; `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` only compacts earlier; section 10 |
| Antigravity | Automatic checkpoint near the context limit; `/compact [instructions]` checkpoints on demand; no window flag in `agy --help` (section 11) |

## 5. MCP servers

- Shared custom server: `academy_operations` (registered in each CLI's section 1 file). `ont` (`ont mcp`) is registered only where configured; use `ont` CLI otherwise (`ONTOLOGY-USE.md`).
- Never copy another CLI's personal config/plugin cache into custom MCP configs.
- Registered, enabled, handshake OK, tool visible, and effect allowed are five separate facts.
- `academy_operations` uses one lock/account: only the current lesson owner acts; never bypass via direct HTTP/browser/shell; never swap in an unaccepted binary.
- Read configs for keys/commands/args only — never print credential values.

## 6. Hooks

Claude Code (`~/.claude/settings.json`: `UserPromptSubmit`, `Stop`) and Antigravity (`~/.gemini/config/hooks.json`: `PreInvocation`, `Stop`) invoke `/usr/local/bin/ap request || exit 1` (`timeout: 30`, synchronous, registered once; `|| exit 1` keeps an exit-2 refusal from blocking prompts) to record human messages (`specs/ap/request.md`). Explicit hookless `ap request` remains first-class in every CLI.

- Claude `UserPromptSubmit`: records verified (`words_from`) if transcript already has the line, else unverified at UTC second.
- Antigravity `PreInvocation`: reads `conversationId`, `lastUserInput`, `transcriptPath`, `cwd`; deduplicates per `(conversationId, lastUserInput)`; `words_from.record` takes Antigravity `transcript.jsonl` and `.claude/projects/` records.
- Agent handling of hook output:
  - `recorded <key> (verified|unverified, unrouted)`: do not record twice; route (`op: route`) or supersede in the same turn.
  - `not recorded by the hook`: record only if it is a human message (hooks skip subagents, harness envelopes, slash commands).
  - `Stop`: route or set aside every hook-recorded request before ending the turn.
  - No hook line (or queued mid-turn message, section 12): record explicitly with `ap request`; set aside duplicates if a hook later records the same queued message.
- Grok Build also reads Claude Code's hook settings, and Codex runs a hook only once its definition is trusted; neither input is the hook form's of `ap request` (Claude and Antigravity records only): record their messages with `ap request`.
- Never export hook-disable globals or remove MCP servers to isolate a worker; use per-run flags (sections 9–11, 13).

## 7. Skills

| Skill | Source |
| --- | --- |
| `lead`, `herdr`, `report`, `ontology-engineering`, `egress-tunnel` | `lifecycle-platform` `content/skills/` |
| `academy-lesson-day`, `academy-dailyrecord-authoring`, `academy-prestudy-review` | `academy-platform` `content/skills/` |
| Built-in / marketplace / synced | Vendor CLI only |

Installed path: `/root/.agents/skills/<skill>/SKILL.md`, linked symmetrically into `~/.claude/skills/` and `~/.gemini/config/skills/` by `scripts/install-content.sh`. Grok and Codex read `/root/.agents/skills/` themselves. Edit source repos only (`BUILD-AND-DELIVERY.md` section 6). Only `name` and `description` frontmatter fields are portable across CLIs.

## 8. Private memory of each CLI

| CLI | Location | Loaded when |
| --- | --- | --- |
| Claude Code | `~/.claude/projects/<project>/memory/` (`MEMORY.md` + entries; `<project>` is the Git repository, shared by its worktrees and subdirectories) | Every session in that repository |
| Antigravity | `~/.gemini/antigravity-cli/brain/` | Per conversation |
| Grok Build, Codex | Memory (`--experimental-memory`; `[features] memories`) | Never enable it (`AGENTS.md` section 6) |

Private memory is unreviewed and invisible to other agents (`AGENTS.md` section 5). Delete any entry contradicting shared instructions or task state.

## 9. A stage or a unit of work on this host

- Start one stage (`implementer`, `fixer`, `verifier`, `reviewer`, `writer`) on Claude Code or Antigravity (`runtime: "agy"`) via `ap run < request.json` (`crates/ap/README.md`, "One stage"): headless in a transient systemd scope with `timeout_seconds`, `<out>.run.json` output and allow-list `bwrap` confinement (host secrets and `private/` hidden).
- Run a full unit pipeline via `ap unit run <key>` (`specs/ap/unit-run.md`).
- `compact_window` (`100000`–`1000000`) sets `CLAUDE_CODE_AUTO_COMPACT_WINDOW` on Claude stages and warns/no-ops on `agy`. `env` refuses `CLAUDE_*` names (`env_forbidden`).
- Raw commands (sections 10–11) are for non-stage probes and eval readers.

## 10. Claude Code without a terminal UI

Single-run flags change no saved config. Account dir: `~/.claude` or `CLAUDE_CONFIG_DIR`.

| Need | Flag / detail |
| --- | --- |
| Run | `claude --print --output-format stream-json --verbose --model <model> --effort <effort> --session-id <uuid> "<prompt>"` (`--add-dir <dir>`; `stream-json` with `--print` needs `--verbose`) |
| Time / budget cap | Wrap in `timeout <sec>` or `ap run`; `--max-turns <n>`, `--max-budget-usd <amt>` |
| Permissions | `--permission-mode bypassPermissions` (skip prompts); `--permission-mode auto` (classifier approves/denies without human); `--permission-mode dontAsk` + `--allowedTools "<rule>"`; `--permission-prompts none` (denials in `result.permission_denials`) |
| Isolation | `--strict-mcp-config` (+ `--mcp-config <file>`); `--settings '{"disableAllHooks":true,"autoMemoryEnabled":false}'` (merge all keys into ONE `--settings`); `--disable-slash-commands`; `--setting-sources user`; `--safe-mode` (skips `CLAUDE.md` too; `--bare` needs API key) |
| Compaction window | `--autocompact <tokens>` (this launch only; saves nothing); `CLAUDE_CODE_AUTO_COMPACT_WINDOW` in the environment overrides the flag (a bare number is tokens); `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` lowers only; inspect via `--debug-file` |
| Events & usage | `session_id` on `init`; `result` (`is_error`, `num_turns`, `permission_denials`, `usage`, `modelUsage`); `tool_use` blocks in `assistant` lines |
| Resume | `claude --print --output-format stream-json --verbose --resume <session-id> "<prompt>"` in same cwd |
| Rate limits | `rate_limit_event` (`rate_limit_info.status`, `unifiedWindows.{five_hour,seven_day}.{utilization,resetsAt}`); hit shows `"error":"rate_limit"` / `ap run` exit 75 (`cut`) |

## 11. Antigravity CLI without a terminal UI

Single-run flags change no saved config. Config dir: `~/.gemini`.

| Need | Flag / detail |
| --- | --- |
| Run | `agy --print "<prompt>" --output-format stream-json --model <slug> --effort <effort>` (`--add-dir <dir>`; `agy models` lists slugs; stdin JSON: `--input-format stream-json` and `--output-format stream-json`, no `--print`, one `{"event":"user","message":{"content":"<prompt>"}}` line per turn) |
| Auto-update | `AGY_CLI_DISABLE_AUTO_UPDATE=true` (a short-lived `--bg-updater` child may still spawn) |
| Time bound | `--print-timeout <duration>` (e.g. `15m`; may stop output while turn finishes — read result before retrying) |
| Permissions & confinement | `--dangerously-skip-permissions` (approve all); `--mode auto\|accept-edits\|plan`. `agy --print` runs in `auto` where the terminal sandbox is available (not where unprivileged user namespaces are blocked), else in `default`, where an action needing approval is soft-denied (the run goes on, exit 0, a notice on stderr). Grant ahead with `permissions.allow` rules (`~/.gemini/antigravity-cli/settings.json`, or `--settings` for one run); `--sandbox` forces the sandbox. ALWAYS wrap headless runs in allow-list `bwrap` |
| Isolation (MCP/hooks/skills) | No CLI flag: run with disposable `HOME=<dir>` containing symlinks only for `.gemini/antigravity-cli/antigravity-oauth-token` (and `.gemini/{AGENTS,GEMINI}.md` if needed) and no `.gemini/config/` (never edit `mcp_config.json` or run `agy mcp disable/remove`). Also `--disable-slash-commands`, `--settings '<json>'` |
| Compaction | Automatic checkpoint near the limit; `/compact` on demand; check `/context` in TUI |
| Events & usage | `conversation_id` on `init`/`step_update`/`result`; `result.{response,status,error,usage}`; `step_update` (`step_type: "tool"`, `tool_name`, `tool_info`) |
| Resume | `agy --print "<prompt>" --output-format stream-json --conversation <conversation_id>` in same cwd & `HOME` (`--continue` for latest) |
| Quota | `agy usage` (`--json` for JSON) or `agy --print /usage` (tab-separated model group, limit, remaining %, reset time); a model group shares a weekly and a five-hour limit |

## 12. Claude Code's code mode

In code-mode JS REPL turns:
- Blocking wait: one `ap status --wait <intent>` with `--timeout` per section 2.
- UTF-8 byte count: `unescape(encodeURIComponent(s)).length` (no `Buffer`/`TextEncoder`/`process`).
- Stdin JSON: write a file and redirect `< file`, never `< /dev/stdin`.
- Backslashes in shell commands: store regex in a JS string and interpolate `${re}` (template literals pass `\\` verbatim).
- Mid-turn user messages: `queue-operation` (`operation: "enqueue"`) lines in the session record (section 3), matched by text.

## 13. Grok Build and Codex without a terminal UI

Config dirs: `~/.grok` and `$CODEX_HOME` (default `~/.codex`). Sign-in on a remote machine: `grok login --device-auth`, `codex login` (`codex login status` exits 0 when signed in); in scripts `XAI_API_KEY`. Wrap every headless run in allow-list `bwrap` (section 11); `grok --always-approve`, `codex --sandbox danger-full-access` and `codex --dangerously-bypass-approvals-and-sandbox` need task authority.

| Need | Grok Build | Codex |
| --- | --- | --- |
| Run | `grok --no-auto-update -p "<prompt>" --output-format streaming-json --model <model> --effort <effort> --cwd <dir>` (formats `plain`, `json`, `streaming-json`; `grok agent stdio` is ACP) | `codex exec "<prompt>" --json --sandbox workspace-write --cd <dir> --model <model>` (read-only sandbox unless set; `-o <file>` writes the final message) |
| Bounds and isolation | `--max-turns <n>`; `--no-memory`, `--no-subagents`; `--allow`, `--deny`, `--sandbox <profile>` | `--ignore-user-config`, `--ignore-rules`; project config and MCP load only for a trusted project (never `--trust`) |
| Session | `--session-id <uuid>` names a new one; `json` output has `.sessionId`; `grok sessions list`; resume `--resume <session-id>` in the same cwd | Rollouts under `$CODEX_HOME/sessions/` unless `--ephemeral`; `thread.started` has `thread_id`; resume `codex exec resume <session-id>` |
