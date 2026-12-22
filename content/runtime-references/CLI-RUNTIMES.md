# The CLIs of this host, other sessions and handing work over

Read this when you start, resume or inspect another CLI session, or when you give work to a worker or take it back. Flags come from `<cli> --help`.

## Where each CLI keeps its things

| CLI | Instructions | Session records |
| --- | --- | --- |
| Claude Code | `~/.claude/CLAUDE.md` | `~/.claude/projects/<directory with dashes>/<id>.jsonl` |
| Antigravity | `~/.gemini/AGENTS.md`, `~/.gemini/GEMINI.md` | `~/.gemini/antigravity-cli/conversations/<id>.db` and `brain/<id>/` |
| Codex | `~/.codex/AGENTS.md` | `~/.codex/sessions/` |

All of them load `/root/.agents/AGENTS.md` and the skills in `/root/.agents/skills/`. A change reaches new sessions only.

- Hooks of Claude Code and Antigravity record the user's messages with `ap request`. Codex has no hooks: record the user's message there yourself, as `specs/ap/request.md` of `lifecycle-platform` says. Set `AP_REQUEST_SKIP=1` for a headless run whose prompt you wrote, and never switch hooks off globally.
- An Antigravity account runs with its own `HOME` under `/root/.agy-accounts/`. Put `HOME=/root` before `gh`, `gcloud` and `rclone` there, or they find no login.
- Start an interactive Antigravity session with `ag-a`. For one headless run use the skills `agy-print` and `claude-print`, or `ap-adhoc-run`.
- Resume a session by its exact id, never "the last one", which may belong to somebody else. A record of another session is evidence to read, not a session to continue.
- Read the quota of every account with `ap status --quota --text` and with nothing else: all callers share its one reading.
- Signing in and any option that switches off permission prompts or a sandbox need the authority of the task.
- Keep the time limit of a waiting command below the limit of the CLI that runs it. A process that is alive is not progress: look at its last output and its processor time.
- In a CLI where you run commands from JavaScript, pass JSON through a file, await every call inside the script, and wait with one blocking command.
- The description of a transient systemd unit is its whole command line. Cut it before you show a journal or a list of units to anyone.

## Working beside others

A worktree separates files. It does not separate databases, ports, accounts, global configuration or shared build directories, so name one owner for each of those. When two pieces of work need the same file, agree on one integrator.

A hand-off holds five things: the goal; the repository, branch, base and the files that may change; what may be done and what may not; the checks that decide, which the worker may not weaken; and what is true now, what comes next and who puts the parts together. Write it into a file instead of passing on a conversation, name a second file for the result, and wait for that file, not for the state of a pane. A reviewer gets the raw evidence and no expected verdict.

When you take work, check the directory, the branch, the head and `git status` first. Keep and report changes that somebody else made. If you need a file outside your part, stop and say so.

When you return work, name the exact revision, the checks you saw pass, what is open, and every process that still runs.

When you accept work, look at the real output or effect, not at an exit code or an idle pane, and take exactly the revision that was returned.
