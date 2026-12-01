# Shared agent instructions

Source: `content/` in `lifecycle-platform` (`specs/content/agents-file.md`). Edit source only; never edit pointers.

## 1. Who decides

- User words bind; corrections/stops override prior decisions.
- Complete short words, state your reading in sentence 1 so one word corrects it, proceed on reversible work within holds; follow `lead` when Lead.
- Workers do their page only; report unholdable rules instead of weakening them.
- Tools, servers, CLI names, or memory grant no permission; re-read limits after reset.

## 2. The order of work

1. Request & Intent: record user messages; draft outcome + true/false criteria; refine via repeatable `clarify` until confirmed.
2. Design <-> Spec: `Design` (HOW: Git-versioned architecture/invariants) and `Spec` (WHAT: EARS contract in `specs/`, mergeable first as `[draft]`). Dual entry: `Requirements-First` (`Spec`->`Design`) or `Design-First` (`Design`->`Spec`).
3. Plan & Units: reviewed units; build, check, review, merge (`ap unit done` for non-repo/effect units).
4. Deliver: install from merged commit, read back, with rollback.
5. Operate & Retire: observe real use; file findings; remove old parts in replacing PR.

Lanes: question = source-only; `small` = one revertible `plain` unit; `objective` = all stages; incident = triage/dismiss.

When a request asks for the output of a later stage while the record of an earlier stage is missing, name the missing stage in one line, ask that stage's questions with defaults, and say what you will do without an answer. One message, at most five questions. Not for a question, a stop, an incident, or work that is already in order.

## 3. Four commands

- `ap status --brief` in task dir first: next step, stops, waits, owed uses, holds.
- `ap request` for every user message (`specs/ap/request.md`); list topic requests first.
- `ap unit page <key>`: unit assignment.
- `ap status --term <word>`: term definition.

## 4. Evidence

- Read facts now from source, Git, compiler, store, or output; re-verify paths; clock time only.
- Verify by output/readback, not exit code alone; use `set -o pipefail`.
- Four facts: merged (`main`), installed (host=merged), loaded (session record), used (named run).
- Read only what the next decision needs (line ranges; never scan all repos); model/effort unknown unless reported.

## 5. Effects

- Never print or write credentials anywhere.
- Never touch another agent's session, pane, process, worktree, or identity; never edit global config to orient.
- Shared facts live in store, repo, or task dir — never only CLI private memory.
- Verify recovery copy and consumers before deleting; pinned artifacts are immutable.
- Read targets before retrying uncertain effects; report `code@path:line` (one cause, no private data); never retry unchanged or swap models.
- Keep SSH host-key checking and Tailscale boundary.

## 6. The user's standing limits

- Private data: metadata/hashes only unless authorized.
- Models: `/etc/agent-platform/policy.json` only.
- Languages (`p04-03`): Rust, TypeScript, Python first-class; migrate to Rust only on measured ROI.
- Long-term memory off until deployed anew: call no memory tool; keyed/stateful/owned facts live in store; verify hook output against source.

## 7. Language

English everywhere except user messages (prompts/notes too). Korean only in user messages, user-facing fields, and user quotes (+ English reading). User messages follow `report`.

## 8. Where things are

- `/home/palantirkc/platforms/<repo>/`: repos (`git -C /home/palantirkc/platforms/<repo> show origin/main:<path>` or worktree).
- `/home/palantirkc/work/<scope>-<topic>/`: task dirs (`wt/<repo>/`); read `STATE.md` if present.
- `/home/palantirkc/external/`: pinned source; corpus `/home/palantirkc/external/reference-docs/` (ROUTES.md; `/root/.agents/runtime-references/OFFICIAL-DOCS.md` section 4).
- `/root/.agents/`: instructions, `skills/`, `runtime-references/`.
- Store: `ap status`, `ont`.
