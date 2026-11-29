# The coding CLIs on this host: files, commands and what a session loads

Read this when you start, run without a terminal UI, resume or configure a CLI (permissions, MCP servers, hooks, compaction, events, usage limit, account), register an MCP server, or must check what a session loaded. The CLIs are Claude Code (`claude`) and Antigravity (`agy`). A command below shows the mechanism. It is not permission to launch, authenticate, update or change configuration: that comes from the task's STATE.

| I need | Section |
| --- | --- |
| The file a CLI reads for instructions, MCP servers or skills | 1 |
| The command that starts, runs once or resumes a session | 2 |
| To show what a session loaded | 3 |
| The compaction control | 4 |
| The rules for MCP servers | 5 |
| Hooks; skill sources; a CLI's private memory | 6; 7; 8 |
| A stage or a unit of work on this host (`ap run`, `ap unit`) | 9 |
| Claude Code or the Antigravity CLI without a terminal UI: the run, permission modes, what loads and how to keep it out of one run, compaction, events, resume, usage limit, account | 10, 11 |
| Claude Code's code mode, where a turn is one script: the forms of its REPL | 12 |

## 1. Files per CLI

| CLI | Shared-instruction pointer | Custom MCP servers: file / section | Skills it lists |
| --- | --- | --- | --- |
| Claude Code | `~/.claude/CLAUDE.md` (a file that imports the shared file with an `@` line) | `~/.claude.json` / `mcpServers` | `~/.claude/skills/` (symlinks to the shared skills of section 7 that the user chose) |
| Antigravity | `~/.gemini/AGENTS.md` and `~/.gemini/GEMINI.md` (symlinks) | `~/.gemini/config/mcp_config.json` / `mcpServers` | `~/.gemini/config/skills/` (symlinks) |

Every pointer resolves to `/root/.agents/AGENTS.md`. If a CLI does not show that text in a session, repair its pointer; do not paste the text into a prompt as a permanent fix and do not create a copy.

## 2. Start, run without a terminal UI, resume

| CLI | Interactive | Headless (one prompt, then exit) | Resume an exact session |
| --- | --- | --- | --- |
| Claude Code | `claude --model <model> --effort <effort>` in the assigned checkout | `claude --print <prompt>` (section 10; a stage: `ap run`, section 9) | `claude --print --resume <session-id> <prompt>` (section 10) |
| Antigravity | `agy --model <model>` | `agy --print <prompt> --output-format stream-json` (section 11) | `agy --print <prompt> --conversation <id>` (section 11) |

- The Lead of a task runs in the CLI its STATE names (skill `lead`); every CLI of this table may run a worker or a reviewer when the task's assignment file names it.
- Resume by exact session ID, not `--last`, when several sessions exist. A resumed session keeps older instructions and tool definitions: read the task's STATE again before any effect.
- A blocking `ap status --wait <intent>` gets a `--timeout` below the CLI's limit for a foreground command (Claude Code: `BASH_MAX_TIMEOUT_MS`): the default of 14,400 s is above it.
- If a flag is rejected or missing, read that CLI's installed `--help`. Do not run every CLI's help for every task.
- Looking at a CLI's help, configuration or session list does not release a hold on logging in or running a model with it; the hold is in the store (`ap status --text`, HOLDS).
- Update a CLI only with its own updater and only when the task authorizes it. Do not copy an installation recipe.

## 3. What a session loads, and how to check it

"Loaded" means the session's own record shows the text.

| CLI | Session record | Limits you must know |
| --- | --- | --- |
| Claude Code | `~/.claude/projects/<cwd with each / and . as ->/<session-id>.jsonl` (`$CLAUDE_CONFIG_DIR/projects/<cwd with each / and . as ->/<session-id>.jsonl` when that variable is set) | A subagent may not receive project instruction files. Excluding ToolSearch from `--tools` loads every MCP tool schema at start |
| Antigravity | `~/.gemini/antigravity-cli/conversations/<conversation-id>.db` | A native rule include is written `@[label](path)`; a bare `@filename` is a reference, not an include |

- A skill has three separate states: listed in the catalog (name and description only), body read, and applied. A listing does not show that the body was read.
- A handoff therefore names the files to read first, and the receiver names them in its first output. A child agent does not inherit the parent's activated skills.
- A session started with restricted tools or flags shows a restricted inventory: do not report it as that CLI's default.
- A configuration change does not replace what a running session already loaded. Check with a new session of your own; do not restart someone else's.

## 4. Context compaction

The target window is a task decision and is written in the task's STATE. A configured value is not a measured ceiling: read back the effective value. The native control per CLI:

| CLI | Control |
| --- | --- |
| Claude Code | `CLAUDE_CODE_AUTO_COMPACT_WINDOW` and `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` in `~/.claude/settings.json` `env`; read back with `/context` in the terminal UI. For one run: section 10 |
| Antigravity | Automatic: older turns become checkpoint summaries; no flag or setting for the point was found (section 11) |

## 5. MCP servers

- The custom server shared by all CLIs: `academy_operations`, registered directly in every CLI's own file from section 1. The engine's server `ont` (`ont mcp`) is registered only in the CLIs where the task that owns the store registered it: read the CLI's file, and use the command `ont` where the server is absent (`ONTOLOGY-USE.md`).
- Another CLI's personal configuration or plugin cache is never the registration source. Built-in, marketplace, account-synced and plugin servers stay with the CLI that installed them; do not copy them into the custom set and do not edit their caches.
- Registered, enabled, handshake succeeded, tool visible and effect allowed are five different facts. Check the one your next action needs.
- `academy_operations` works on one academy account with one lock: only the current lesson owner named in the Academy task STATE performs its operations. A visible write tool is not write permission. Do not reach the academy source by direct HTTP, browser or shell instead of the server.
- `academy_operations` keeps the launch command, release and credential files its own service defines. Do not put a not-yet-accepted Rust binary in its place.
- When the user excludes a feature for one CLI, use that CLI's own control, keep the previous bytes and read the result back in a new session of your own. That is not uninstalling it for the account.
- When reading a configuration file to reconcile a difference, read key names and the command and arguments only. Never print credential values.

- Installing source changes no registration and no running session.

## 6. Hooks

Where a CLI has hooks, a user message is recorded by the hook of `ap request` (`specs/ap/request.md` R25 to R29). The hook records the human prompt from the hook's input; the entries are Claude Code's, and in Antigravity (`~/.gemini/config/hooks.json`) the agent records the message itself with typed words. Claude Code runs `UserPromptSubmit` before it writes the prompt to `transcript_path`, so the hook records it verified (`words_from` `{record, at}`) when the session record already holds its line, else unverified (`words_verified` false, no `record`) at the system's UTC second. The two entries of the `hooks` setting are `"UserPromptSubmit": [{"hooks":[{"type":"command","command":"/usr/local/bin/ap request || exit 1","timeout":30}]}]` and `"Stop": [{"hooks":[{"type":"command","command":"/usr/local/bin/ap request || exit 1","timeout":30}]}]`, never with `async`, with no argument but `--store`, and in one settings file only: a second registration makes the second call of a prompt end `not recorded` only when both calls fall in the same UTC second (unverified) or read the same line (verified); otherwise it records the prompt twice. The `|| exit 1` is there because exit 2 of a prompt hook blocks the user's prompt, and a refusal of `ap request` before the input is known as a hook's (`usage`, an input over 1 MiB, no JSON) exits 2. The entries are a change of the host's configuration that the Lead makes after delivery, with the previous bytes kept and read back; this paragraph is no permission to make it.

What the agent does on each line of the hook:
- `ap request: recorded <key> (verified, unrouted) ...`: it records the message no second time and routes the request (`op` `route`), or supersedes it with the `words_from` the line gives whenever its kind, its reading or its topic differs from the hook's (the hook's topic is the name of the task's directory).
- `ap request: recorded <key> (unverified, unrouted) ...`: it records the message no second time and, in the same turn, routes the request (`op` `route`) or supersedes it with its kind and reading as typed words, with no `words_from`.
- `ap request: not recorded by the hook ...`: only if the message is the user's (the hook also runs on turns the CLI starts on its own and on prompts a program sends), it records it with `ap request` and the `words_from` the line gives. The hook skips a subagent's prompt (`agent_id`), a harness or channel envelope (a prompt that begins with `<event>`, `<task-notification>`, `<agent-message>`, `<command-message>` or `<local-command-`) and a slash command, so the line of such a prompt needs nothing.
- `Stop`: the agent routes or sets aside each request of the hook in the turn it arrives, so the `Stop` hook does not block the end of the turn; when it does block, the agent routes or sets aside each key its `reason` names.
- No line that says `recorded`: the agent still records a message sent while a turn runs (section 12) and a message of a CLI without the entries. The CLI can deliver a message sent while a turn ran as a prompt when the turn ends, and the hook then records it: an agent that already recorded it from its `queue-operation` line sets the hook's request aside instead of leaving two.

Do not export a hook-disable variable and do not remove an MCP server to isolate a worker. To keep hooks and registered MCP servers out of ONE run, give that run its own flags (sections 10 and 11, `ap run` in section 9): they change no saved configuration and export nothing.

## 7. Skills

| Skill | Source |
| --- | --- |
| `lead`, `herdr`, `report`, `ontology-engineering` | `lifecycle-platform` `content/skills/` |
| `academy-lesson-day`, `academy-dailyrecord-authoring`, `academy-prestudy-review` | `academy-platform` `content/skills/` |
| Account-synced, marketplace and built-in skills | Their CLI or vendor; changed only through that CLI |

Installed shared path: `/root/.agents/skills/<skill>/SKILL.md`. Change a skill in its source repository through review, then install it (`BUILD-AND-DELIVERY.md` section 6); never edit only the installed copy. Frontmatter fields other than `name` and `description` do not behave the same in every CLI.

## 8. Private memory of each CLI

| CLI | Location | Loaded when |
| --- | --- | --- |
| Claude Code | `~/.claude/projects/<cwd with slashes as dashes>/memory/` (`MEMORY.md` index plus one file per entry) | Every session started in that cwd |
| Antigravity | `~/.gemini/antigravity-cli/brain/` | Per conversation |

This memory is private to one CLI and one directory, so no other agent sees it and nothing reviews it. The rule for what may go there is in `/root/.agents/AGENTS.md` section 5. When an entry there contradicts the task's STATE or the shared instructions, STATE and the shared instructions win; delete the entry.

## 9. A stage or a unit of work on this host

- A stage (one implementer, reviewer or fixer session of Claude Code, or of the Antigravity CLI with `runtime: "agy"` in the request; `crates/ap/README.md`, "One stage", the part headed A stage on the Antigravity CLI) is started with `ap run < request.json`: one headless run in its own systemd scope, with a time bound (`timeout_seconds`), its record `<out>.run.json` that another command reads, and, for Claude Code, the flags of section 10 set for you (no MCP server of the account, no hook, no auto-memory, no skill unless asked). A unit (implementer, gate, verifier, acceptance) is run with `ap unit run <key>` (`specs/ap/unit-run.md`). The contract of a stage: `lifecycle-platform` `crates/ap/README.md`, section "One stage". On the Antigravity CLI, a stage admitted before it exists, from a page (`ap unit`'s case) or for a verifier's look, is a reviewer alone (`crates/ap/src/run.rs`, `admit_stage`).
- The raw commands of sections 10 and 11 are for what those two commands do not cover: an Antigravity CLI run that is not a stage, a probe of what a session loads, a reader of a test.
- A Claude stage states its compaction window in the request's `compact_window` (`crates/ap/README.md`, "One stage"): an integer from 100000 to 1000000, carried as `CLAUDE_CODE_AUTO_COMPACT_WINDOW` in the `env` of the CLI's `--settings` value; without it the account's settings decide. A stage of the Antigravity CLI refuses the member: `invalid_input` at the field `compact_window` (`crates/ap/src/run.rs`, `unbuilt`). A request's `env` still refuses a name beginning `CLAUDE_` (`env_forbidden`).

## 10. Claude Code without a terminal UI

Every row is for ONE run and changes no saved file. The account is `~/.claude`, or the directory in `CLAUDE_CONFIG_DIR`.

| Need | Command or setting |
| --- | --- |
| The run | `claude --print --output-format stream-json --verbose --model <model> --effort <effort> --session-id <new uuid> "<prompt>"`, started in the working directory (another directory the tools may use: `--add-dir <dir>`). The prompt is the last argument or comes on stdin. `stream-json` with `--print` requires `--verbose`. Exit 0 on success, non-zero when the run fails, 143 on SIGTERM |
| A time bound | None of wall time. `--max-turns <n>` caps turns, `--max-budget-usd <amount>` the spend. Wrap the command in `timeout <seconds>`, or use `ap run` (section 9) |
| No permission prompts | `--permission-mode bypassPermissions`: every check is skipped; the few calls that would still prompt are denied in a `--print` run |
| A model decides each approval, no person | `--permission-mode auto`: a classifier model reviews each call instead of a person; a blocked call does not run and the run goes on. It needs a model that supports it; otherwise the session starts in manual mode |
| Only pre-approved calls | `--permission-mode dontAsk` (reads inside the working directories, plus `--allowedTools "<rule>"`); anything that would prompt is denied |
| A call needs an approval | With no mode given a `--print` run starts in manual mode and denies the call. `--permission-prompts none`: nobody answers, anything that would prompt is denied. Denials are listed in `permission_denials` of the `result` line |
| What a run loads from the account | Instruction pointer `CLAUDE.md`, skills `skills/`, MCP servers (`~/.claude.json` `mcpServers`, plugins, a project's `.mcp.json`), hooks (`settings.json` `hooks`, plugins), auto-memory (`projects/<cwd>/memory/`) |
| Keep the registered MCP servers out | `--strict-mcp-config` (only servers of `--mcp-config <file>` load) |
| Keep hooks and auto-memory out | `--settings '{"disableAllHooks":true,"autoMemoryEnabled":false}'` |
| Several settings for one run | One `--settings` whose JSON holds every key of the run: a second `--settings` replaces the first, so merge the keys (hooks, auto-memory and the `env` compaction window) into one JSON instead of passing two |
| Keep skills and slash commands out | `--disable-slash-commands` |
| Keep the project's settings files out | `--setting-sources user` |
| Keep everything of the account out, `CLAUDE.md` included | `--safe-mode` (skips `CLAUDE.md`, skills, plugins, hooks, MCP servers, auto-memory; login, model and built-in tools work). `--bare` also skips `CLAUDE.md` but reads no subscription login: it needs an API key |
| The compaction window of one run | `--settings '{"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"<tokens>"}}'`: the value counts tokens and beats the same variable in the account's `settings.json`, the `--autocompact <tokens>` flag and the `autoCompactWindow` setting. `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` (a percentage of that window) can only lower the point. The window is capped at the model's context window |
| Read the window back | No documented read-back in a headless run (`/context` in the terminal UI). `--debug-file <path>` writes a line `autocompact: … effectiveWindow=<n>` (seen on this host, not documented) |
| Session id in the events | `session_id` of the first line `{"type":"system","subtype":"init"}`, and of every later line |
| Final answer | `result` of the line `{"type":"result"}`, with `is_error`, `num_turns`, `permission_denials` |
| A tool call | A content block `{"type":"tool_use","name":…,"input":…}` in a line `{"type":"assistant"}` |
| Usage | `usage` (`input_tokens`, `output_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`) and `modelUsage` of the `result` line |
| Resume | `claude --print --output-format stream-json --verbose --resume <session-id> "<next prompt>"`, in the same working directory: the session id stays the same and the session record grows |
| At a usage limit | The session ends with the message `You've hit your <window> limit · resets <time>`; in the session record that last line has `"error":"rate_limit"` and `"apiError":"usage_limit_reached"`. `ap run` counts such a run as `cut` (exit 75) |
| The remaining quota | Each `rate_limit_event` line: `rate_limit_info.status` (`allowed`, `allowed_warning`, `rejected`) and per window of `rate_limit_info.unifiedWindows` (`five_hour`, `seven_day`) `utilization` (the fraction used) and `resetsAt` (epoch seconds). `overageStatus` is not the limit's status |
| Another account or configuration directory | `CLAUDE_CONFIG_DIR=<dir> claude …`: settings, session records and plugins are read from and written under that directory |

## 11. Antigravity CLI without a terminal UI

Every row is for ONE run and changes no saved file. The configuration directory is `~/.gemini`.

| Need | Command or setting |
| --- | --- |
| The run | `agy --print "<prompt>" --output-format stream-json --model <slug> --effort <effort>`, started in the working directory (no flag names it; another directory: `--add-dir <dir>`). `agy models` lists the slugs; a name that is not a slug is refused (exit 1, `status` `ERROR`). A prompt on stdin needs `--input-format stream-json`: one line `{"event":"user","message":{"content":"<prompt>"}}` per turn, without `--print` |
| The auto-update of one run | Set `AGY_CLI_DISABLE_AUTO_UPDATE=1` in the run's environment, the variable the CLI holds for disabling its auto-update. A short-lived `--bg-updater` child can still start, so the variable does not show that no updater process appears |
| A time bound | `--print-timeout <duration>` (for example `15m`); without it there is none. The bound can end the output while the turn still runs: read the result before retrying |
| No permission prompts | `--dangerously-skip-permissions`: every tool call is approved (the `init` line shows `permission_mode` `always-proceed`) |
| A model decides each approval, no person | `--mode auto`: workspace edits are approved, commands run in the terminal sandbox, and a command outside it is evaluated automatically, so safe, reversible ones run and risky ones still need an approval. It needs the terminal sandbox; where that is missing a headless run prints a warning and goes on in the default mode |
| A call needs an approval | What was measured, not what the flags promise. Without either flag a `read_file` is soft-denied: the run goes on and exits 0, stderr names the denied permission, the `result` lists it in `denied_actions`, and the response can be empty. A command is not: `agy --print` runs `run_command` with no approval, the command writes outside the working directory and reaches the network, and `--sandbox` changes none of this. Only a confinement outside the CLI held (`bwrap` with the root read-only): start a headless run inside one, and never take a soft denial for a limit. Allow named calls for one run: `--settings '{"permissions":{"allow":["command(rg)","read_file(<dir>)"]}}'` |
| What a run loads from the home | Instruction pointers `~/.gemini/AGENTS.md` and `~/.gemini/GEMINI.md`, skills `~/.gemini/config/skills/`, MCP servers `~/.gemini/config/mcp_config.json`, hooks `~/.gemini/config/hooks.json`, per-conversation memory `~/.gemini/antigravity-cli/brain/` |
| Keep the registered MCP servers, hooks and skills out | No flag does it. Start the run with `HOME=<a new directory>` that holds `.gemini/antigravity-cli/antigravity-oauth-token` as a symbolic link to the real token (to keep the shared instructions, also links `.gemini/AGENTS.md` and `.gemini/GEMINI.md`) and no `.gemini/config/`: no MCP server starts, and the conversation is written under that directory. Link the token, never copy it; remove the directory afterwards. Never use `agy mcp disable`, `agy mcp remove` or an edit of `mcp_config.json` for one run: they change the registration for every session |
| Keep slash commands out; one setting for one run | `--disable-slash-commands`; `--settings '<JSON of settings.json keys>'` (never saved) |
| Compaction | Automatic: older turns become checkpoint summaries. No flag or setting for the point was found; `/context` in the terminal UI shows how often it happened |
| Session id in the events | `conversation_id` of the line `{"event":"init"}`, of every `step_update` and of the `result`. It cannot be chosen |
| Final answer | `result.response` of the line `{"event":"result"}`, with `result.status` (`SUCCESS`, `ERROR`, …) and `result.error` |
| A tool call | A line `{"event":"step_update"}` whose `step_update.step_type` is `tool`, with `tool_name` and `tool_info` (`name`, `parameters`) |
| Usage | `result.usage`: `input_tokens`, `output_tokens`, `thinking_tokens`, `cache_read_tokens`, `total_tokens`, summed over the conversation |
| Resume | `agy --print "<next prompt>" --output-format stream-json --conversation <conversation_id>`, in the same working directory and with the same `HOME`: the id stays the same. `--continue` takes the most recent conversation |
| At a usage limit | Not documented and not seen. A run that fails exits non-zero and writes the cause to stderr; the `result` has `status` `ERROR` and `error` |
| The remaining quota | `agy --print /usage` (no model turn): one tab-separated line per limit: model group, limit, the remaining percent, the reset time |
| Another account or configuration directory | No flag or variable is documented. `HOME=<dir>` moves the whole `~/.gemini` (row "Keep the registered MCP servers" above) |

## 12. Claude Code's code mode

In code mode a turn is one JavaScript script run in a REPL, and a shell command is a template string. These are the forms Lead sessions got wrong:

| Need | Form |
| --- | --- |
| The wait at the end of a turn | One blocking `ap status --wait <intent>` inside the script, its `--timeout` as section 2 says |
| The byte count of a text `s` | `unescape(encodeURIComponent(s)).length`. The REPL has no `Buffer`, `TextEncoder`, `require` or `process` |
| A request on standard input | Write the request to a file and redirect it with `< file`. Never `< /dev/stdin` |
| A regular expression, or other text with backslashes, in a shell command | Hold it in a JavaScript string and put it into the command as a `${}` value. The template passes its text to the shell as written: a backslash doubled for JavaScript stays doubled, so `sed -n '/^## 2\\./,$p'` written in the template matched nothing |
| A message the user sent during the turn | A line of the session record (section 3) with `"type":"queue-operation"` and `"operation":"enqueue"`; its `content` holds the text and its `timestamp` the time. It is not a `user` line. Pick it by its text, not as the last line of the record |
