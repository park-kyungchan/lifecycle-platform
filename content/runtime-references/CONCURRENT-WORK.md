# Working alongside other agents

Ownership, handoff, and return using Git and the store only (no extra registry/lease DB/scheduler).

## 1. Ownership

- Unit page (`ap unit page <key>`) or packet fixes repo, branch, base, write set, and forbidden targets. Separate read-only review, isolated-worktree implementation, and integration.
- Concurrent writers need separate worktrees or disjoint write sets (worktrees do not isolate global configs, DBs, ports, accounts, or target dirs).
- Shared files (`Cargo.lock`, schemas, generated outputs, workflows, rulesets, global/CLI configs) have one integrator (Lead by default); propose changes to the integrator. Serialize Cargo under `/var/lib/agent-platform/build.lock` (`BUILD-AND-DELIVERY.md` section 2).

## 2. Handoff packet

Compact packet, never a transcript: (1) goal; (2) repo, branch, base, write set, `Read first:` `path:a-b`; (3) allowed/forbidden effects; (4) fixed checks (worker may not weaken verification), report path, completion line; (5) state, prerequisites, integrator, next action.

- First worker output lists files read. Default to a fresh worker (resume same scope only with reason in `ap unit amend`). Reviews ALWAYS run fresh with raw evidence and no suggested verdict. `ap run` disables hooks/auto-memory unless requested; file `open_finding` if irrelevant memory misled a worker.
- On phase changes (research -> build, eval -> write-up), write a handoff file and start a fresh session; never compact mid-task.

## 3. Receiving & returning work

- Verify `cwd`, `git rev-parse --git-common-dir`, branch, HEAD, `git status` before editing; preserve and report edits made by others; stay inside write set (stop and report if changes are needed outside it or to shared files); halt dependent steps on dependency failure; cap subprocess runtime/output; run affected checks.
- Report exact revision/diff, observed check outputs, unresolved findings, remaining child processes.
- Accepting agents verify real output/effect (never exit 0 or `idle` alone), inspect session records (`CLI-RUNTIMES.md` section 3) if unsure, integrate only the returned revision, keep commit/push/merge/install separate, and close cleanly (`lead/SKILL.md` section 3).

## 4. Herdr

Only when `HERDR_ENV=1` and authorized (skill `herdr`, `references/native-control.md`): target returned IDs (`wN`, `wN:tN`, `wN:pN`), never by title/position; `--no-focus`, one tab per worker in its assigned cwd. Prefer `ap unit`/`ap run` for standard stages; Herdr for watched interactive sessions. `idle`/`done` != finished; inspect `blocked` dialogs before replying (logins/payments stay with user). Pass consistent `--machine` for remote hosts.
