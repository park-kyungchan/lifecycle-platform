# Coding CLIs on this host

Read when starting, running headless, resuming, or inspecting Claude Code (`claude`), Antigravity (`agy`), Grok Build (`grok`), or Codex (`codex`), MCPs, hooks, or skills. Commands show mechanisms; authority comes from the task.

## 1. Files per CLI

| CLI | Instruction pointer | MCP config | Skills dir |
| --- | --- | --- | --- |
| Claude Code | `~/.claude/CLAUDE.md` (`@` import) | `~/.claude.json` (`mcpServers`) | `~/.claude/skills/` -> `/root/.agents/skills/*` |
| Antigravity | `~/.gemini/AGENTS.md`, `GEMINI.md` | `~/.gemini/config/mcp_config.json` | `~/.gemini/config/skills/` -> `/root/.agents/skills/*` |
| Grok Build | `~/.grok/AGENTS.md` | `~/.grok/config.toml` (`[mcp_servers.<name>]`) | `/root/.agents/skills/` (native) |
| Codex | `~/.codex/AGENTS.md` | `~/.codex/config.toml` (`[mcp_servers.<name>]`) | `/root/.agents/skills/` (native) |

All pointers resolve to `/root/.agents/AGENTS.md`. Under `/root/.agy-accounts/<acct>`, prefix `HOME=/root` for `gh`, `gcloud`, or `rclone`. Start interactive Antigravity tabs as `ag-a` (`agy-a` alias if present); `agy-print` picks account a/b by quota. Grok also reads Claude's files (facts may load twice).

## 2. Launch, headless, and resume

| CLI | Interactive | Headless | Resume exact session |
| --- | --- | --- | --- |
| Claude Code | `claude --model <m> --effort <e>` | `claude --print "<p>"` (section 10) | `claude --print --resume <id> "<p>"` |
| Antigravity | `agy --model <m>` | `agy --print "<p>" --output-format stream-json` (section 11) | `agy --print "<p>" --conversation <id>` |
| Grok Build | `grok --model <m> --effort <e>` | `grok -p "<p>" --output-format streaming-json` (section 13) | `grok -p "<p>" --resume <id>` |
| Codex | `codex --model <m>` | `codex exec "<p>" --json` (section 13) | `codex exec resume <id>` |

- Resume by exact ID only (never `--last`); re-read task limits after resume.
- Session env precedence in `ap`: `--session` > `AP_SESSION_ID` > `CLAUDE_CODE_SESSION_ID` / `AGY_CONVERSATION_ID` (Grok: pass `--session`).
- Keep `ap status --wait <intent> --timeout <sec>` below CLI timeout (e.g. `BASH_MAX_TIMEOUT_MS`). Check `<cli> --help` on unknown flags; update via native updater with task authority only; inspecting config never lifts a hold (`ap status --text`).

## 3. Session records

- Claude `~/.claude/projects/<cwd-dashes>/<id>.jsonl` (`$CLAUDE_CONFIG_DIR`); Antigravity `~/.gemini/antigravity-cli/conversations/<id>.db` + `brain/<id>/.system_generated/logs/transcript.jsonl` (`@[label](path)` includes natively). Config edits apply to new sessions only; child agents inherit no parent skills.

## 4. Compaction

Claude `/autocompact <size>`, `autoCompactWindow`, or `--autocompact <tokens>` (section 10); Antigravity auto-checkpoint or `/compact [instructions]` (no window flag).

## 5. MCP servers

- Shared: `academy_operations` (one lock/account; only active lesson owner acts; never bypass via direct HTTP/browser/shell or swap unaccepted binaries; never print credential values), `ont` (`ont mcp`) where configured, else `ont` CLI (`ONTOLOGY-USE.md`).
- Remote MCPs (Drive, NotebookLM) are optional; check active CLI config, else `ap-drive` / `google-ultra`.
- Registered, enabled, handshake OK, tool visible, effect allowed are five distinct facts. Never copy another CLI's cache into MCP configs.

## 6. Hooks (`ap request`)

Claude (`UserPromptSubmit`, `Stop`) and Antigravity (`PreInvocation`, `Stop` in `~/.gemini/config/hooks.json` and account profiles) run `/usr/local/bin/ap request || exit 1` (`timeout: 30`); `scripts/install-content.sh` merges `deploy/hooks/`. Hookless `ap request` remains first-class (`specs/ap/request.md`).

- `UserPromptSubmit`: silent on envelope prompts (R27); verified (`words_from`) if flushed. `PreInvocation`: deduplicates `(conversationId, lastUserInput)`. `Stop`: upgrades unverified hook records (restoring human-verified Claude rows), folds same-burst resends into one with a count, routes hook requests to a session's single open intent with a notice, and advises if unrouted remain (R28, R30).
- `recorded <key>` -> route/supersede; `not recorded` -> record if human; `AP_REQUEST_SKIP=1` exits 0 unread (R31); `AP_REQUEST_STARTED_BY=<origin>` records agent-started runs and sets them aside unless Claude verified a human line (R32). Grok/Codex lack hooks: call `ap request`. Never export global hook-disable vars; use per-run flags and unset `AP_REQUEST_STARTED_BY` before interactive runs.

## 7. Skills

- `lifecycle-platform` `content/skills/`: `lead`, `herdr`, `report`, `ontology-engineering`, `egress-tunnel`, `google-ultra`, `agy-print`, `claude-print`, `forest-keeper`.
- `academy-platform` `content/skills/`: `academy-lesson-day`, `academy-dailyrecord-authoring`, `academy-prestudy-review`, `academy-counseling`.
- Installed at `/root/.agents/skills/<skill>/SKILL.md` (linked into Claude/Antigravity; Grok/Codex native). Edit source repos only (`BUILD-AND-DELIVERY.md` section 6). Only `name` and `description` frontmatter are portable.

## 8. Private memory

Claude `~/.claude/projects/<project>/memory/`; Antigravity `~/.gemini/antigravity-cli/brain/`; Grok/Codex `--experimental-memory` / `[features] memories` (never enable, `AGENTS.md` section 6). Private memory is invisible to other agents; store shared facts in PG17 (`ONTOLOGY-USE.md`).

## 9. Stages, pacing, and standing policy

- Start stages via `ap run < request.json` (`crates/ap/README.md`, "One stage"); unit pipeline via `ap unit run <key>` (`specs/ap/unit-run.md`). Wrap headless runs in `bwrap`; authors and reviewers are those `/etc/agent-platform/policy.json` admits, and the reviewer is of another model family than the author (`AGENTS.md` section 6). Cross-family reviews use `ap run`/`ap review`, never direct CLI on stage accounts.
- The `ontology.qualified` key of `/etc/agent-platform/policy.json` is checked by `ap unit ready` for `kind == schema` only (passes when absent/empty); it does not replace policy allowlists.
- `codex` stages mount stripped `auth.json` under `CODEX_HOME`, cap effort (`low`/`medium`/`high`), ignore `compact_window`/`compact_percent`, and cannot resume (`specs/ap/run.md`). `env` refuses `CLAUDE_*`, `CODEX_*`, `OPENAI_*` (`env_forbidden`).
- Live reads:
  - `ont fn sql_pace <<< '{"parameters":{"pool":"quota-agy"}}'` (pacing / `in_flight_max` / `start_allowed`)
  - `ont fn sql_pool_daily_share <<< '{}'` (daily pool share)
  - `ont fn sql_active_suppressions <<< '{}'` (active pauses)
  - `ont fn sql_route_model <<< '{}'` (live model/pool ranking)
  - `ap measure sessions` (session telemetry, `specs/ap/measure.md`)
- Live process != progress: check CPU, last stream event, lock holders; guards read refusal `code`, not text. Record `systemctl is-active` before stopping timers; restart only those. `tailscale status` `-` means offline (check `--json` `Online`).

## 10. Claude Code headless

`claude --print --output-format stream-json --verbose --model <m> --effort <e> --session-id <uuid> "<p>"` (`--add-dir <dir>`). Resume: `--resume <id>` in same cwd.

- Caps/perms: `timeout <sec>`, `--max-turns <n>`, `--max-budget-usd <amt>`, `--permission-mode bypassPermissions|auto|dontAsk` (`--allowedTools`), `--permission-prompts none`.
- Isolation: `--strict-mcp-config`, `--settings '{"disableAllHooks":true,"autoMemoryEnabled":false}'`, `--disable-slash-commands`, `--setting-sources user`, `--safe-mode` (`--bare` needs API key).
- Compaction: `--autocompact <tokens>`, `CLAUDE_CODE_AUTO_COMPACT_WINDOW`, `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` (lowers only).
- Events/limits: `init.session_id`, `result.{is_error,num_turns,permission_denials,usage,modelUsage}`, `rate_limit_event` (`"error":"rate_limit"` / `ap run` exit 75 `cut`).

## 11. Antigravity headless

`agy --print "<p>" --output-format stream-json --model <slug> --effort <e>` (`--add-dir <dir>`, `agy models`, stdin JSON via `--input-format stream-json` without `--print`). Resume: `--conversation <id>` in same cwd & `HOME`.

- Safety/bounds: `AGY_CLI_DISABLE_AUTO_UPDATE=true`, `--print-timeout <dur>` (read result before retry), `--dangerously-skip-permissions` or `--mode auto|accept-edits|plan` (`auto` needs terminal sandbox, else `default` soft-denies exit 0), wrap in `bwrap`.
- Isolation: disposable `HOME` linking only `.gemini/antigravity-cli/antigravity-oauth-token` + pointers (no `.gemini/config/`); never edit `mcp_config.json`, `agy mcp disable/remove`, or `HOME=` a stage home.
- One-off runs: `scripts/ap-adhoc-run` (enforces the `policy.json` allowlist; it still starts `claude`, `codex` and a Claude model through `agy` only for `task=review`; 3-tier cross-family review fallback via `--runtime auto --task review`), `agy-print` (`agy-pick --task ...`), `claude-print` (`claude-pick --task review` or `author`, no API keys), bulk non-PII `ap-batch-vertex`.
- Usage of every account (Claude, Codex, Antigravity): `ap status --quota --text`, and no other read. It answers in milliseconds from one shared reading, at most two minutes old, with used and left percent, the time to the reset and whether the present pace reaches the limit first; `STALE` names a reading that could not be renewed. Do not call `agy usage`, `codex app-server` or a usage endpoint yourself. Without `--text` it is JSON for scripts.

## 12. Claude Code code mode

In JS REPL turns: one blocking `ap status --wait <intent>`; UTF-8 bytes `unescape(encodeURIComponent(s)).length`; stdin JSON via file (`< file`, never `< /dev/stdin`); regex in JS string `${re}`; await `.then` inside script; mid-turn messages appear as `queue-operation` (`"enqueue"`) in session record.

## 13. Grok Build and Codex headless

Sign-in: `grok login --device-auth`, `codex login` (`XAI_API_KEY` in scripts). Wrap in `bwrap`; `grok --always-approve`, `codex --sandbox danger-full-access`, `codex --dangerously-bypass-approvals-and-sandbox` need task authority.

- **Grok**: `grok --no-auto-update -p "<p>" --output-format streaming-json --model <m> --effort <e> --cwd <dir>` (`--max-turns`, `--no-memory`, `--no-subagents`, `--sandbox <profile>`, `--resume <id>`).
- **Codex**: `codex exec "<p>" --json --sandbox workspace-write --cd <dir> --model <m>` (`-o <file>`, `--ignore-user-config`, `--ignore-rules`, never `--trust`, `codex exec resume <id>`).
