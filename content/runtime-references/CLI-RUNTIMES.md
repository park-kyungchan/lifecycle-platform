# The coding CLIs on this host: files, commands and what a session loads

Read when starting, running headless, resuming, or configuring Claude Code (`claude`), Antigravity (`agy`), Grok Build (`grok`) or Codex (`codex`), registering MCP servers, or verifying what a session loaded. Commands show mechanisms, not permission (which comes from task authority).

Sections: 1 files; 2 start/resume; 3 session records; 4 compaction; 5 MCP; 6 hooks; 7 skills; 8 private memory; 9 stages; 10 Claude headless; 11 Antigravity headless; 12 Claude code mode; 13 Grok & Codex headless.

## 1. Files per CLI

| CLI | Instruction pointer | Custom MCP config | Skills directory |
| --- | --- | --- | --- |
| Claude Code | `~/.claude/CLAUDE.md` (`@` import) | `~/.claude.json` / `mcpServers` | `~/.claude/skills/` (symlinks to `/root/.agents/skills/*`) |
| Antigravity | `~/.gemini/AGENTS.md`, `~/.gemini/GEMINI.md` (symlinks) | `~/.gemini/config/mcp_config.json` / `mcpServers` | `~/.gemini/config/skills/` (symlinks to `/root/.agents/skills/*`) |
| Grok Build | `~/.grok/AGENTS.md` (symlink) | `~/.grok/config.toml` / `[mcp_servers.<name>]` | `/root/.agents/skills/`, native |
| Codex | `~/.codex/AGENTS.md` (symlink -> `/root/.agents/AGENTS.md`) | `~/.codex/config.toml` / `[mcp_servers.<name>]` | `/root/.agents/skills/`, native |

All pointers resolve to `/root/.agents/AGENTS.md`; repair broken pointers instead of pasting instructions. Antigravity multi-account profiles (`/root/.agy-accounts/<acct>`) override `HOME`: prefix `HOME=/root` when calling `gh`, `gcloud`, or `rclone` so they read `/root/.config/` credentials. Grok Build and Codex exist only where `command -v grok|codex` answers; Grok also reads Claude Code's files, so a fact can load twice.

## 2. Start, run without a terminal UI, resume

| CLI | Interactive | Headless | Resume exact session |
| --- | --- | --- | --- |
| Claude Code | `claude --model <model> --effort <effort>` | `claude --print <prompt>` (section 10; stage: `ap run`, section 9) | `claude --print --resume <session-id> <prompt>` |
| Antigravity | `agy --model <model>` | `agy --print <prompt> --output-format stream-json` (section 11) | `agy --print <prompt> --conversation <id>` |
| Grok Build | `grok --model <model> --effort <effort>` | `grok -p <prompt> --output-format streaming-json` (section 13) | `grok -p <prompt> --resume <session-id>` |
| Codex | `codex --model <model>` | `codex exec "<prompt>" --json` (section 13) | `codex exec resume <session-id>` |

- Resume by exact session/conversation ID, never `--last`; re-read task limits after resuming.
- Neutral session env precedence for `ap`: `--session` > `AP_SESSION_ID` > `CLAUDE_CODE_SESSION_ID` / `AGY_CONVERSATION_ID` (Grok: pass `--session`).
- Pass `--timeout` below the CLI foreground command limit (e.g., `BASH_MAX_TIMEOUT_MS`) to `ap status --wait <intent>`.
- Check `<cli> --help` on unknown flags; update only with native updater and task authority; inspecting config never lifts a store hold (`ap status --text`).

## 3. What a session loads, and how to check it

| CLI | Session record | Key limits |
| --- | --- | --- |
| Claude Code | `~/.claude/projects/<cwd-dashes>/<session-id>.jsonl` (or `$CLAUDE_CONFIG_DIR/projects/<cwd-dashes>/<session-id>.jsonl`) | Subagents may omit project files; excluding ToolSearch loads all MCP schemas |
| Antigravity | `~/.gemini/antigravity-cli/conversations/<conversation-id>.db` + `brain/<id>/.system_generated/logs/transcript.jsonl` | Native include is `@[label](path)`; bare `@filename` is a reference only |

Listing, body read, and application of a skill are distinct; child agents inherit no parent-activated skills. Config edits apply to new sessions only.

## 4. Context compaction

| CLI | Native control |
| --- | --- |
| Claude Code | `/autocompact <size>`, `autoCompactWindow` in `~/.claude/settings.json`, or `--autocompact <tokens>` (one launch); `CLAUDE_CODE_AUTO_COMPACT_WINDOW` overrides; `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` lowers only (section 10) |
| Antigravity | Automatic checkpoint near limit; `/compact [instructions]` on demand; no window flag in `agy --help` (section 11) |

## 5. MCP servers

- Shared custom servers: `academy_operations` (registered in each CLI's section 1 file); `ont` (`ont mcp`) where configured, else `ont` CLI (`ONTOLOGY-USE.md`).
- Remote MCPs (Google Drive `https://drivemcp.googleapis.com/mcp/v1`, NotebookLM) are optional/unregistered unless configured in section 1 MCP settings; use `scripts/ap-drive` / `google-ultra` otherwise.
- Never copy another CLI's cache into custom MCP configs. Registered, enabled, handshake OK, tool visible, and effect allowed are five separate facts.
- `academy_operations` uses one lock/account: only the current lesson owner acts; never bypass via direct HTTP/browser/shell or swap unaccepted binaries. Never print credential values.

## 6. Hooks

Claude Code (`~/.claude/settings.json`: `UserPromptSubmit`, `Stop`) and Antigravity (`~/.gemini/config/hooks.json`: `PreInvocation`, `Stop`) run `/usr/local/bin/ap request || exit 1` (`timeout: 30`, synchronous) to record human messages (`specs/ap/request.md`); hookless `ap request` remains first-class.

- Claude `UserPromptSubmit`: records verified (`words_from`) if transcript already holds the line, else unverified at UTC second.
- Antigravity `PreInvocation`: reads `conversationId`, `lastUserInput`, `transcriptPath`, `cwd`; deduplicates per `(conversationId, lastUserInput)`; `words_from.record` reads Antigravity `transcript.jsonl` and `.claude/projects/`.
- Handling: `recorded <key> (...)` -> route or supersede without re-recording; `not recorded by the hook` -> record only if human message; `Stop` -> route/set aside hook-recorded requests before turn end; queued mid-turn messages (section 12) -> record with `ap request` and set aside later hook duplicates.
- Hook skip (`specs/ap/request.md` R31): `AP_REQUEST_SKIP=1` in hook mode (never explicit `op` calls) makes `ap request` exit 0 with zero file/store reads. Grok/Codex lack hook envelopes; record via `ap request`. Never export global hook-disable vars or strip MCP configs; use per-run flags (sections 9–11, 13).

## 7. Skills

| Skill | Source |
| --- | --- |
| `lead`, `herdr`, `report`, `ontology-engineering`, `egress-tunnel`, `google-ultra` | `lifecycle-platform` `content/skills/` |
| `academy-lesson-day`, `academy-dailyrecord-authoring`, `academy-prestudy-review`, `academy-counseling` | `academy-platform` `content/skills/` |
| Built-in / marketplace / synced | Vendor CLI only |

Installed at `/root/.agents/skills/<skill>/SKILL.md`, symlinked into `~/.claude/skills/` and `~/.gemini/config/skills/` by `scripts/install-content.sh`; Grok and Codex read `/root/.agents/skills/` natively. Edit source repos only (`BUILD-AND-DELIVERY.md` section 6). Only `name` and `description` frontmatter fields are portable.

## 8. Private memory of each CLI

| CLI | Location | Loaded when |
| --- | --- | --- |
| Claude Code | `~/.claude/projects/<project>/memory/` (`MEMORY.md` + entries, shared across worktrees) | Every session in that repo |
| Antigravity | `~/.gemini/antigravity-cli/brain/` | Per conversation |
| Grok Build, Codex | `--experimental-memory` / `[features] memories` | Never enable (`AGENTS.md` section 6) |

Private memory is unreviewed and invisible to other agents (`AGENTS.md` section 5); delete entries contradicting shared instructions or task state.

## 9. A stage or a unit of work on this host

- Start one default stage (`implementer`, `fixer`, `verifier`, `reviewer`) on `claude`, `agy` (`runtime: "agy"`), or `codex` (`runtime: "codex"`) via `ap run < request.json` (`crates/ap/README.md`, "One stage"): headless in a transient systemd scope with `timeout_seconds`, `<out>.run.json`, and allow-list `bwrap` confinement (secrets, `private/` hidden).
- `codex` stages mount derived `auth.json` (refresh token stripped) under `CODEX_HOME=<home>`, cap `effort` to `low`/`medium`/`high`, ignore `compact_window`/`compact_percent` with warning, and cannot resume (`specs/ap/run.md`).
- Telemetry of the three runtimes: `ap measure sessions` (`specs/ap/measure.md`).
- A live process is not progress: read CPU, the last stream event and lock holders first. Guards read a refusal's `code`, never its text. Before stopping timers keep `systemctl is-active`; restart only those. `tailscale status` `-` means no connection: read `--json` `Online`.
- Full unit pipeline: `ap unit run <key>` (`specs/ap/unit-run.md`). `compact_window` (`100000`–`1000000`) sets `CLAUDE_CODE_AUTO_COMPACT_WINDOW` on Claude; `env` refuses `CLAUDE_*`, `CODEX_*`, and `OPENAI_*` (`env_forbidden`).

## 10. Claude Code without a terminal UI

Account dir: `~/.claude` or `CLAUDE_CONFIG_DIR`.

| Need | Flag / detail |
| --- | --- |
| Run | `claude --print --output-format stream-json --verbose --model <model> --effort <effort> --session-id <uuid> "<prompt>"` (`--add-dir <dir>`; `stream-json` needs `--verbose`) |
| Caps | `timeout <sec>` or `ap run`; `--max-turns <n>`, `--max-budget-usd <amt>` |
| Permissions | `--permission-mode bypassPermissions`; `auto`; `dontAsk` + `--allowedTools "<rule>"`; `--permission-prompts none` (`result.permission_denials`) |
| Isolation | `--strict-mcp-config` (+ `--mcp-config <file>`); `--settings '{"disableAllHooks":true,"autoMemoryEnabled":false}'`; `--disable-slash-commands`; `--setting-sources user`; `--safe-mode` (`--bare` needs API key) |
| Compaction | `--autocompact <tokens>` (launch only); `CLAUDE_CODE_AUTO_COMPACT_WINDOW` overrides; `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` lowers only; `--debug-file` |
| Events & usage | `session_id` on `init`; `result` (`is_error`, `num_turns`, `permission_denials`, `usage`, `modelUsage`); `tool_use` in `assistant` |
| Resume | `claude --print --output-format stream-json --verbose --resume <session-id> "<prompt>"` in same cwd |
| Subagents | async; follow up: `SendMessage`; cost: `subagents/*.jsonl` |
| Rate limits | `rate_limit_event` (`rate_limit_info.status`, `unifiedWindows.{five_hour,seven_day}`); `"error":"rate_limit"` / `ap run` exit 75 (`cut`) |

## 11. Antigravity CLI without a terminal UI

Config dir: `~/.gemini` (multi-account profiles `/root/.agy-accounts/<acct>` override `HOME`; prefix `HOME=/root` for `gh`/`gcloud`/`rclone`).

| Need | Flag / detail |
| --- | --- |
| Run | `agy --print "<prompt>" --output-format stream-json --model <slug> --effort <effort>` (`--add-dir <dir>`; `agy models` lists slugs; stdin JSON: `--input-format stream-json` + `--output-format stream-json`, no `--print`) |
| Auto-update / bound | `AGY_CLI_DISABLE_AUTO_UPDATE=true`; `--print-timeout <duration>` (e.g. `15m`; read result before retrying) |
| Permissions | `--dangerously-skip-permissions`; `--mode auto\|accept-edits\|plan` (`auto` needs terminal sandbox, else `default` soft-denies exit 0); `permissions.allow` in settings; wrap headless runs in `bwrap` |
| Isolation | Disposable `HOME=<dir>` symlinking only `.gemini/antigravity-cli/antigravity-oauth-token` (and pointers) without `.gemini/config/` (never edit `mcp_config.json` or `agy mcp disable/remove`); `--disable-slash-commands`, `--settings '<json>'` |
| Compaction & events | Auto-checkpoint near limit; `/compact`; `/context` in TUI. `conversation_id` on `init`/`step_update`/`result`; `result.{response,status,error,usage}` |
| Resume & quota | `--conversation <conversation_id>` in same cwd & `HOME` (`--continue` latest). `agy usage` (`--json`) or `agy --print /usage` |

## 12. Claude Code's code mode

In code-mode JS REPL turns:
- Blocking wait: one `ap status --wait <intent>` with `--timeout` per section 2.
- UTF-8 byte count: `unescape(encodeURIComponent(s)).length` (no `Buffer`/`TextEncoder`/`process`).
- Stdin JSON: write a file and redirect `< file`, never `< /dev/stdin`.
- Backslashes: store regex in a JS string and interpolate `${re}` (template literals pass `\\` verbatim).
- A `.then` left after the script ends makes no call: await chains inside.
- Mid-turn user messages: `queue-operation` (`operation: "enqueue"`) lines in the session record (section 3), matched by text.

## 13. Grok Build and Codex without a terminal UI

Config dirs: `~/.grok` and `$CODEX_HOME` (`~/.codex`). Sign-in: `grok login --device-auth`, `codex login` (`codex login status`); `XAI_API_KEY` in scripts. Wrap headless runs in `bwrap` (section 11); `grok --always-approve`, `codex --sandbox danger-full-access`, and `codex --dangerously-bypass-approvals-and-sandbox` require task authority.

| Need | Grok Build | Codex |
| --- | --- | --- |
| Run | `grok --no-auto-update -p "<prompt>" --output-format streaming-json --model <model> --effort <effort> --cwd <dir>` (`plain`, `json`, `streaming-json`; `grok agent stdio` ACP) | `codex exec "<prompt>" --json --sandbox workspace-write --cd <dir> --model <model>` (`-o <file>` final message) |
| Isolation | `--max-turns <n>`; `--no-memory`, `--no-subagents`; `--allow`, `--deny`, `--sandbox <profile>` | `--ignore-user-config`, `--ignore-rules`; project config/MCP load only for trusted projects (never `--trust`) |
| Session | `--session-id <uuid>`; `.sessionId` in JSON; `grok sessions list`; `--resume <session-id>` in same cwd | Rollouts under `$CODEX_HOME/sessions/` unless `--ephemeral`; `thread.started` -> `thread_id`; `codex exec resume <session-id>` |
