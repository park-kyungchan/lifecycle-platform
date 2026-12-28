# The CLIs of this host and other sessions

Read this when you start, resume or inspect another CLI session, or when others work beside you. Flags come from `<cli> --help`.

## Where each CLI keeps its things

| CLI | Instructions | Session records |
| --- | --- | --- |
| Claude Code | `~/.claude/CLAUDE.md` | `~/.claude/projects/<directory with dashes>/<id>.jsonl` |
| Antigravity | `~/.gemini/AGENTS.md`, `~/.gemini/GEMINI.md` | `~/.gemini/antigravity-cli/conversations/<id>.db` and `brain/<id>/` |
| Codex | `~/.codex/AGENTS.md` | `~/.codex/sessions/` |

All of them load `/root/.agents/AGENTS.md` and the skills in `/root/.agents/skills/`. A change reaches new sessions only.

- Hooks of Claude Code and Antigravity record the user's messages with `ap request`. Codex has no hooks: record the user's message there yourself, as `specs/ap/request.md` of `lifecycle-platform` says. Set `AP_REQUEST_SKIP=1` for a headless run whose prompt you wrote, and never switch hooks off globally.
- An Antigravity account runs with its own `HOME` under `/root/.agy-accounts/`. Put `HOME=/root` before `gh`, `git push`, `gcloud` and `rclone` there, or they find no login; say so in the brief of an Antigravity worker.
- Start an interactive Antigravity worker with `ag-a` (which runs `agy-a --dangerously-skip-permissions`; `agy-a` alone sets account A's `HOME` and ADC without skipping permission prompts). Open an AGY Lead with `/root/.agents/skills/lead/scripts/open-agy-lead`. For one headless run use the skills `agy-print` and `claude-print`, or `ap-adhoc-run`.
- Resume a session by its exact id, never "the last one", which may belong to somebody else. A record of another session is evidence to read, not a session to continue.
- Read the quota of every account with `ap status --quota --text` and with nothing else: all callers share its one reading.
- The SSH targets of the PC and the cloud, user included, stand in `hosts` of `/etc/agent-platform/policy.json`. A name without its user logs in as root and is refused.
- Signing in and any option that switches off permission prompts or a sandbox need the authority of the task.
- Keep the time limit of a waiting command below the limit of the CLI that runs it. A process that is alive is not progress: look at its last output and its processor time.
- In a CLI where you run commands from JavaScript, pass JSON through a file, await every call inside the script, and wait with one blocking command.
- The description of a transient systemd unit is its whole command line. Cut it before you show a journal or a list of units to anyone.

## Working beside others

A worktree separates files. It does not separate databases, ports, accounts, global configuration or shared build directories, so name one owner for each of those. When two pieces of work need the same file, agree on one integrator.

What an order to a worker holds is in `/root/.agents/skills/lead/references/forms.md`.

When you take work, check the directory, the branch, the head and `git status` first. Keep and report changes that somebody else made. If you need a file outside your part, stop and say so.

When you return work, name the exact revision, the checks you saw pass, what is open, and every process that still runs.

When you accept work, look at the real output or effect, not at an exit code or an idle pane, and take exactly the revision that was returned.
