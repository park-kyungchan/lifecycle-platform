# The coding CLIs on this host: files, commands and what a session loads

Read when starting, running headless, resuming, or configuring Claude Code (`claude`), Antigravity (`agy`), Grok Build (`grok`) or Codex (`codex`), MCPs, or session load checks. Commands show mechanisms; permission comes from task authority.

Sections: 1 files; 2 start/resume; 3 records; 4 compaction; 5 MCP; 6 hooks; 7 skills; 8 memory; 9 stages; 10 Claude; 11 Antigravity; 12 Claude code mode; 13 Grok & Codex.

## 1. Files per CLI

| CLI | Instruction pointer | Custom MCP config | Skills directory |
| --- | --- | --- | --- |
| Claude Code | `~/.claude/CLAUDE.md` (`@` import) | `~/.claude.json` / `mcpServers` | `~/.claude/skills/` (symlinks to `/root/.agents/skills/*`) |
| Antigravity | `~/.gemini/AGENTS.md`, `~/.gemini/GEMINI.md` (symlinks) | `~/.gemini/config/mcp_config.json` / `mcpServers` | `~/.gemini/config/skills/` (symlinks to `/root/.agents/skills/*`) |
| Grok Build | `~/.grok/AGENTS.md` (symlink) | `~/.grok/config.toml` / `[mcp_servers.<name>]` | `/root/.agents/skills/`, native |
| Codex | `~/.codex/AGENTS.md` (symlink) | `~/.codex/config.toml` / `[mcp_servers.<name>]` | `/root/.agents/skills/`, native |

All pointers resolve to `/root/.agents/AGENTS.md`; repair broken ones instead of pasting. Antigravity multi-account profiles (`/root/.agy-accounts/<acct>`) override `HOME`: prefix `HOME=/root` for `gh`, `gcloud`, or `rclone` so they read `/root/.config/`. Agents start Antigravity as `agy-a`; only skill `agy-print` picks `HOME` of account a or b by quota. Grok Build and Codex exist where `command -v grok|codex` answers; Grok also reads Claude's files, so facts can load twice.

## 2. Start, run without a terminal UI, resume

| CLI | Interactive | Headless | Resume exact session |
| --- | --- | --- | --- |
| Claude Code | `claude --model <model> --effort <effort>` | `claude --print <prompt>` (section 10; stage: `ap run`, section 9) | `claude --print --resume <session-id> <prompt>` |
| Antigravity | `agy --model <model>` | `agy --print <prompt> --output-format stream-json` (section 11) | `agy --print <prompt> --conversation <id>` |
| Grok Build | `grok --model <model> --effort <effort>` | `grok -p <prompt> --output-format streaming-json` (section 13) | `grok -p <prompt> --resume <session-id>` |
| Codex | `codex --model <model>` | `codex exec "<prompt>" --json` (section 13) | `codex exec resume <session-id>` |

- Resume by exact session/conversation ID, never `--last`; re-read task limits after resuming.
- Neutral session env precedence for `ap`: `--session` > `AP_SESSION_ID` > `CLAUDE_CODE_SESSION_ID` / `AGY_CONVERSATION_ID` (Grok: pass `--session`).
- Pass `--timeout` below the CLI command limit (e.g. `BASH_MAX_TIMEOUT_MS`) to `ap status --wait <intent>`.
- Check `<cli> --help` on unknown flags; update via native updater with task authority only; inspecting config never lifts a hold (`ap status --text`).

## 3. What a session loads, and how to check it

| CLI | Session record | Key limits |
| --- | --- | --- |
| Claude Code | `~/.claude/projects/<cwd-dashes>/<session-id>.jsonl` (or under `$CLAUDE_CONFIG_DIR`) | Subagents may omit project files; excluding ToolSearch loads all MCP schemas |
| Antigravity | `~/.gemini/antigravity-cli/conversations/<conversation-id>.db` + `brain/<id>/.system_generated/logs/transcript.jsonl` | Native include is `@[label](path)`; bare `@filename` is a reference only |

Listing, body read, and skill use are distinct; child agents inherit no parent skills. Config edits affect new sessions only.

## 4. Context compaction

| CLI | Native control |
| --- | --- |
| Claude Code | `/autocompact <size>`, `autoCompactWindow` in `~/.claude/settings.json`, or `--autocompact <tokens>` (one launch); environment overrides: section 10 |
| Antigravity | Automatic checkpoint near limit; `/compact [instructions]` on demand; no window flag in `agy --help` (section 11) |

## 5. MCP servers

- Shared custom servers: `academy_operations` (registered in section 1 files); `ont` (`ont mcp`) where configured, else `ont` CLI (`ONTOLOGY-USE.md`).
- Remote MCPs (Drive `https://drivemcp.googleapis.com/mcp/v1`, NotebookLM) are optional unless configured in section 1; else use `scripts/ap-drive` / `google-ultra`.
- Never copy another CLI's cache into custom MCP configs. Registered, enabled, handshake OK, tool visible, effect allowed are five separate facts.
- `academy_operations` uses one lock/account: only the current lesson owner acts; never bypass via direct HTTP/browser/shell or swap unaccepted binaries. Never print credential values.

## 6. Hooks

Claude (`~/.claude/settings.json` + policy `claude` accounts: `UserPromptSubmit`, `Stop`) and Antigravity (`~/.gemini/config/hooks.json`, `/root/.agy-accounts/<acct>/.gemini/config/hooks.json`: `ap-request` `PreInvocation`, `Stop`) run `/usr/local/bin/ap request || exit 1` (`timeout: 30`); `scripts/install-content.sh` merges `deploy/hooks/`. Hookless `ap request` remains first-class (`specs/ap/request.md`).

- Claude `UserPromptSubmit`: silent on envelope prompts (R27); verified (`words_from`) if flushed, else unverified at UTC second.
- Antigravity `PreInvocation`: reads `conversationId`, `lastUserInput`, `transcriptPath`, `cwd`; deduplicates per `(conversationId, lastUserInput)`.
- `Stop` (both): re-reads record to upgrade unverified hook records (keeping route), then advises non-blockingly if unrouted.
- Handling: `recorded <key>` -> route/supersede; `not recorded` -> record if human; mid-turn queue (section 12) -> `ap request`, set aside duplicates.
- Skip (`specs/ap/request.md` R31): `AP_REQUEST_SKIP=1` in hook mode exits 0 unread. Grok/Codex lack hooks; call `ap request`. Never export global hook-disable vars; use per-run flags (sections 9–11, 13).

## 7. Skills

| Skill | Source |
| --- | --- |
| `lead`, `herdr`, `report`, `ontology-engineering`, `egress-tunnel`, `google-ultra`, `agy-print`, `claude-print` | `lifecycle-platform` `content/skills/` |
| `academy-lesson-day`, `academy-dailyrecord-authoring`, `academy-prestudy-review`, `academy-counseling` | `academy-platform` `content/skills/` |
| Built-in / marketplace / synced | Vendor CLI only |

Installed at `/root/.agents/skills/<skill>/SKILL.md`, linked into `~/.claude/skills/` and `~/.gemini/config/skills/` by `scripts/install-content.sh` (Grok/Codex read natively). Edit source repos only (`BUILD-AND-DELIVERY.md` section 6). Only `name` and `description` frontmatter are portable.

## 8. Private memory of each CLI

| CLI | Location | Loaded when |
| --- | --- | --- |
| Claude Code | `~/.claude/projects/<project>/memory/` (`MEMORY.md` + entries, shared across worktrees) | Every session in that repo |
| Antigravity | `~/.gemini/antigravity-cli/brain/` | Per conversation |
| Grok Build, Codex | `--experimental-memory` / `[features] memories` | Never enable (`AGENTS.md` section 6) |

Private memory is unreviewed and invisible to other agents (`AGENTS.md` section 5); delete entries contradicting shared instructions or task state.

## 9. A stage or a unit of work on this host

- Start a stage (`implementer`, `fixer`, `verifier`, `reviewer`) on `claude`, `agy`, or `codex` via `ap run < request.json` (`crates/ap/README.md`, "One stage"): transient systemd scope, `timeout_seconds`, `<out>.run.json`, allow-list `bwrap` (secrets/`private/` hidden). Cross-family reviews run via `ap run` (or `ap review`), never a direct CLI on a stage account.
- `codex` stages mount stripped `auth.json` under `CODEX_HOME=<home>`, cap `effort` (`low`/`medium`/`high`), ignore `compact_window`/`compact_percent`, cannot resume (`specs/ap/run.md`).
- Telemetry of the three runtimes: `ap measure sessions` (`specs/ap/measure.md`).
- Live process != progress: check CPU, last stream event, lock holders first. Guards read refusal `code`, never text. Before stopping timers keep `systemctl is-active`; restart only those. `tailscale status` `-` means offline: read `--json` `Online`.
- Unit pipeline: `ap unit run <key>` (`specs/ap/unit-run.md`). `compact_window` (`100000`–`1000000`) sets `CLAUDE_CODE_AUTO_COMPACT_WINDOW` on Claude; `env` refuses `CLAUDE_*`, `CODEX_*`, `OPENAI_*` (`env_forbidden`).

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

Config dir: `~/.gemini` (multi-account profiles: section 1).

| Need | Flag / detail |
| --- | --- |
| Run | `agy --print "<prompt>" --output-format stream-json --model <slug> --effort <effort>` (`--add-dir <dir>`; `agy models` lists slugs; stdin JSON: `--input-format stream-json` + `--output-format stream-json`, no `--print`) |
| Auto-update / bound | `AGY_CLI_DISABLE_AUTO_UPDATE=true`; `--print-timeout <duration>` (e.g. `15m`; read result before retrying) |
| Permissions | `--dangerously-skip-permissions`; `--mode auto\|accept-edits\|plan` (`auto` needs terminal sandbox, else `default` soft-denies exit 0); `permissions.allow`; wrap headless runs in `bwrap` |
| Isolation | Disposable `HOME=<dir>` linking only `.gemini/antigravity-cli/antigravity-oauth-token` + pointers, no `.gemini/config/` (never edit `mcp_config.json`, `agy mcp disable/remove`, or `HOME=` a stage home); `--disable-slash-commands`, `--settings '<json>'` |
| Compaction & events | Auto-checkpoint near limit; `/compact`; `/context` (TUI). `conversation_id` on `init`/`step_update`/`result`; `result.{response,status,error,usage}` |
| Resume & quota | `--conversation <conversation_id>` in same cwd & `HOME` (`--continue` latest). `agy usage` (`--json`) or `agy --print /usage` |
| One-off run from Claude Code | Skill `agy-print`: `skills/agy-print/scripts/agy-pick --task extract\|bounded\|debug\|review\|design` picks family, effort and account (`a`/`b`) with weekly floor |
| One-off run from AGY / Codex | Skill `claude-print`: `skills/claude-print/scripts/claude-pick --task lookup\|check\|review\|design\|arch` picks tier, effort and subscription account (`api_key_accounts` excluded) |

## 12. Claude Code's code mode

In code-mode JS REPL turns:
- Blocking wait: one `ap status --wait <intent>` (section 2).
- UTF-8 byte count: `unescape(encodeURIComponent(s)).length` (no `Buffer`/`TextEncoder`/`process`).
- Stdin JSON: write a file and redirect `< file`, never `< /dev/stdin`.
- Backslashes: store regex in a JS string, interpolate `${re}` (templates pass `\\` verbatim).
- Unawaited `.then` after script end makes no call: await inside.
- Mid-turn messages: `queue-operation` (`"enqueue"`) in session record (section 3), matched by text.

## 13. Grok Build and Codex without a terminal UI

Config dirs: `~/.grok`, `$CODEX_HOME` (`~/.codex`). Sign-in: `grok login --device-auth`, `codex login` (`codex login status`); `XAI_API_KEY` in scripts. Wrap headless runs in `bwrap` (section 11); `grok --always-approve`, `codex --sandbox danger-full-access`, `codex --dangerously-bypass-approvals-and-sandbox` need task authority.

| Need | Grok Build | Codex |
| --- | --- | --- |
| Run | `grok --no-auto-update -p "<prompt>" --output-format streaming-json --model <model> --effort <effort> --cwd <dir>` (`plain`, `json`, `streaming-json`; `grok agent stdio` ACP) | `codex exec "<prompt>" --json --sandbox workspace-write --cd <dir> --model <model>` (`-o <file>` final message) |
| Isolation | `--max-turns <n>`; `--no-memory`, `--no-subagents`; `--allow`, `--deny`, `--sandbox <profile>` | `--ignore-user-config`, `--ignore-rules`; project config/MCP only if trusted (never `--trust`) |
| Session | `--session-id <uuid>`; `.sessionId` in JSON; `grok sessions list`; `--resume <session-id>` in same cwd | Rollouts under `$CODEX_HOME/sessions/` unless `--ephemeral`; `thread.started` -> `thread_id`; `codex exec resume <session-id>` |
