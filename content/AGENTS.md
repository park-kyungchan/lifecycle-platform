# Shared agent instructions

Source: `content/` in `lifecycle-platform` (`specs/content/agents-file.md`). Edit source only; never edit pointers.

## 1. Who decides

- User words bind; corrections/stops override prior decisions.
- Complete short words, state your reading in sentence 1 so one word corrects it, proceed on reversible work within holds; follow `lead` as Lead.
- Workers stay in scope; report unholdable rules instead of weakening them.
- Tools, servers, CLI names or memory grant no permission; re-read limits after reset.

## 2. The order of work

Adaptive SDD risk-tiered pipeline (never fix a bottlenecked workflow with itself):
- Phase 0: prefer deterministic SQL/code & Before/After hooks (`ap status --sql-brief`, `ont fn`, `ap check`) over agents.
- `Low`: 1-pass + `ap check` + CI.
- `Medium`: concise intent + executable tests + single cross-family diff review, <=3 rounds (no page writer/look).
- `High` (engine, schema, security, deploy, guarded): 1. Request & Intent (`clarify`), 2. Design (HOW in Git) <-> Spec (WHAT in `specs/`, dual entry, `[draft]` mergeable), 3. Plan & Units (`ont schema plan`, pages by Lead, one cross-family diff review, `ap unit done`), 4. Deliver (install from merged commit, read back, rollback), 5. Operate & Retire.

Lanes: question = source-only; `small` = one revertible `plain` unit; `objective` = risk-tiered; incident = triage/dismiss.

When a request skips a stage whose record is missing, name it in one line, ask its questions with defaults and state your fallback (one message, <=5 questions; not for questions, stops, incidents or work in order).

## 3. Four commands

- `ap status --sql-brief` (fallback `--brief`) in task dir first: next step, stops, waits, owed uses, holds (`--term <word>`).
- `ap orchestrate status`: orchestrator state, Automate rules, signals.
- `ap deliver plan`: Apollo release plan, constraints, spokes, health probes.
- `ont` & `ap request`: store reads/actions (`ont render`, `ont schema plan`, `ont scenario`) and user intake (`specs/ap/request.md`).

## 4. Evidence

- Read facts now from source, Git, compiler, store, or output; re-verify paths; clock time only.
- Verify by output/readback, not exit code alone; use `set -o pipefail`.
- Four facts: merged (`main`), installed (host=merged), loaded (session record), used (named run).
- Read only what the next decision needs (line ranges; never scan all repos).
- Design/plan/review/verify cite corpus `path:line` for method claims; uncited = finding; unreadable: say so.

## 5. Effects

- Never print or write credentials anywhere.
- Never touch another agent's session, pane, process, worktree or identity; never edit global config to orient.
- Shared facts live in store, repo or task dir — never only CLI private memory.
- Verify recovery copy and consumers before deleting; pinned artifacts are immutable.
- Read targets before retrying uncertain effects; report `code@path:line` (one cause, no private data); never retry unchanged or swap models.
- Keep SSH host-key checking and Tailscale boundary.

## 6. The user's standing limits

- Public repos/outputs: never print/write credentials or commit PII, student text, or private data; local workspace reads follow user authorization.
- Models: `/etc/agent-platform/policy.json` only.
- Languages (`p04-03`): Rust, TypeScript, Python first-class; migrate to Rust only on measured ROI.
- Long-term memory off until deployed anew: call no memory tool; keyed/stateful facts live in store.

## 7. Language

Korean only in user messages, user-facing fields and user quotes (+ English reading); English elsewhere (prompts/notes too). User messages follow `report`.

## 8. Where things are

- `/root/workspace/platforms/<repo>/`: repos (`git -C /root/workspace/platforms/<repo> show origin/main:<path>` or worktree).
- `/root/workspace/work/<scope>-<topic>/`: task dirs (`wt/<repo>/`); `work` store is primary (`STATE.md` scratch/legacy only).
- `/root/workspace/external/`: pinned source; corpus `/root/workspace/external/reference-docs/` (ROUTES.md; `OFFICIAL-DOCS.md` section 4; `palantir/START.md`).
- `/root/.agents/`: instructions, `skills/`, `runtime-references/`.
- Store: `ap status`, `ont`.
