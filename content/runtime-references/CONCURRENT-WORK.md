# Working alongside other agents: ownership, handoff, return

Read when handing work off, receiving work, or sharing a repository, build, or service with another agent. Uses the store and Git only — no extra registry, lease DB, or scheduler.

## 1. Ownership before anyone writes

- A unit's page (`ap unit page <key>`) or packet (section 2) fixes repo, branch, base revision, write set, and forbidden shared targets; `ap unit run` creates the worktree.
- Separate read-only review, implementation in an isolated worktree, and integration.
- Concurrent writers require separate worktrees or strictly disjoint write sets. A worktree isolates files only — not global configs, databases, ports, service accounts, or shared target dirs.
- Shared files have one integrator (Lead unless stated otherwise): `Cargo.lock`/manifests, public schemas, generated outputs, workflows, repo rulesets, global/CLI configs. Propose changes to the integrator.
- Serialize Cargo builds/tests under `/var/lib/agent-platform/build.lock` (`BUILD-AND-DELIVERY.md` section 2).

## 2. Handing work over

Give a worker a compact packet, never a transcript:
1. Goal.
2. Exact targets: repo/checkout, branch, base revision, write set, `Read first:` full paths (`path:a-b`).
3. Allowed and forbidden effects.
4. Fixed verification: checks to run, report path, literal completion line (worker may not weaken verification).
5. Task state / prerequisites, integrator, and next action.

Require the worker's first output to list the files it read. Default to a fresh worker; resume only within the same scope/files when room remains (record why in `ap unit amend`). Reviews ALWAYS run in a fresh context with raw evidence and no suggested verdict. `ap run` disables hooks and auto-memory unless requested; file `open_finding` if irrelevant memory misled a worker.

- Phase change in one session (research to build, eval to write-up): write a handoff file (goal, verified decisions, `path:a-b`), then start or fork a fresh session; do not compact mid-task.

## 3. When you receive work

1. Read named `Read first:` files and list them in your first output.
2. Check cwd, `git rev-parse --git-common-dir`, branch, HEAD, and `git status` before editing; preserve and report edits made by others.
3. Stay strictly inside the write set; stop and report if changes are needed outside it or to shared files (section 1).
4. If a dependency fails, halt dependent steps only.
5. Keep reference inputs read-only; cap subprocess runtime/output; save full logs in task dir and report excerpts.
6. Run the packet's checks (or checks affected by the change); read CI-delegated checks on the pushed head.

## 4. Returning and accepting work

Workers report: exact revision/diff, each check with observed output, unresolved findings, and any remaining child process/build.

Accepting agents:
- Verify actual output/effect — never trust a completion line, exit 0, or `idle` state alone.
- Inspect session records (`CLI-RUNTIMES.md` section 3) when in doubt (note: records cannot prove unrecorded effects did not happen).
- Integrate only the returned revision; treat commit, push, merge, and install as separate authorized effects (`BUILD-AND-DELIVERY.md`).
- Close out cleanly (`lead/SKILL.md` section 3): record results, reconcile processes/builds/uncertain effects, close created tabs.

## 5. Herdr

Use Herdr only when `HERDR_ENV=1` and pane control is authorized (syntax/safety: skill `herdr` and `references/native-control.md`).

- Address panes by returned ID (`wN`, `wN:tN`, `wN:pN`), never by title/position. Open one `--no-focus` tab per worker in its assigned cwd.
- Prefer `ap unit` / `ap run` for standard stages; use Herdr for user-watched/interactive sessions (`herdr agent start <name> --kind <kind> --pane <pane-id> -- <args>`, then `herdr agent prompt <name> "<text>" --wait --timeout <ms>`) or `herdr pane run` only where interactive cannot work.
- Pane states: `idle`/`done` = ready for input; `blocked` = read dialog first (Lead may trust own worker workspace or approve packet-allowed effects; logins/payments stay with user); none proves work finished.
- Rename via positional args (`herdr tab|pane rename <id> <label>`). Pass consistent `--machine` for remote hosts.
