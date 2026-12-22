# Shared agent instructions

Source: `content/` in `lifecycle-platform` (`specs/content/agents-file.md`). Edit source only; never edit pointers.

## 1. Who decides

- User words bind; corrections/stops override. Refute flawed premises first (facts; test NO).
- Complete short words, state reading in sentence 1, proceed reversibly within holds; follow `lead` as Lead.
- Workers stay in scope; report unholdable rules instead of weakening them.
- Tools, servers, CLI names or memory grant no permission; re-read limits after reset.

## 2. The order of work

Risk-tiered SDD (never fix a bottleneck with itself):
- Phase 0: deterministic SQL/code & Before/After hooks (`ap status --sql-brief`, `ont fn`, `ap check`) over agents.
- `Low`: 1-pass + `ap check` + CI.
- `Medium`: concise intent + executable tests + one diff review, at most two external rounds.
- `High` (engine, schema, security, deploy, guarded): 1. Request & Intent (`clarify`), 2. Design (HOW in Git; whole-host: `lead`) <-> Spec (WHAT in `specs/`, dual entry, `[draft]` mergeable), 3. Plan & Units (`ont schema plan`, `ontology/try`, pages by Lead, one diff review, `ap unit done`), 4. Deliver (install merged, read back, rollback), 5. Operate & Retire.

Lanes: question = source-only; `small` = one revertible `plain` unit; `objective` = risk-tiered, design holds Ontology section (decision/data/logic/action/security/answered by), checked at `ap intent design`; incident = triage/dismiss.

If a request skips a stage with no record, name it in one line, ask its questions with defaults and state your fallback (one message, <=5 questions; not for questions, stops, incidents, work in order).

## 3. Four commands

- `ap status --brief` in task dir first: next steps, what waits for the user, what is broken, holds, what is installed. `ap explain <rule|refusal code|name>`: what it means and what to do.
- `ap orchestrate status`: orchestrator state, Automate rules, signals.
- `ap status --sql-brief`: routing, write-set overlaps, next units and service health for the host (at most 6 intents; all open work: `ap status --all --text`).
- `ont` & `ap request`: store reads/actions (`ont render`) and user intake (`specs/ap/request.md`).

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
- Models: `/etc/agent-platform/policy.json` only; authors and reviewers are those it admits, and the reviewer is always of another model family than the author.
- Languages (`p04-03`): Rust, TypeScript, Python first-class; migrate to Rust only on measured ROI.
- Long-term memory off until deployed anew: call no memory tool; keyed/stateful facts in store.

## 7. Language

Korean in user messages/fields/quotes (+ English reading); English elsewhere. User messages follow `report`.

## 8. Where things are

- `/root/workspace/platforms/<repo>/`: repos (`git -C /root/workspace/platforms/<repo> show origin/main:<path>` or worktree).
- `/root/workspace/work/<scope>-<topic>/`: task dirs (`wt/<repo>/`); `work` store is primary (`STATE.md` scratch/legacy only).
- `/root/workspace/external/`: pinned source; corpus `/root/workspace/external/reference-docs/` (ROUTES.md; `OFFICIAL-DOCS.md` section 4; `palantir/START.md`).
- `/root/.agents/`: instructions, `skills/`, `runtime-references/`.
- Store: `ap status`, `ont`.
