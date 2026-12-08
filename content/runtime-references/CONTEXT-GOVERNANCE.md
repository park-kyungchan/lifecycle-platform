# Context governance: which context to load, from which one home

Read when deciding what context to load for a task, which source is authoritative, who writes each kind of record, or what belongs in memory. Handoffs: `CONCURRENT-WORK.md`.

## 1. The order of loading

Stop at the first step that answers:
1. `ap status --sql-brief` (fast SQL brief; fallback `ap status --brief`) in task dir: intents, next action, units, holds (`AGENTS.md` section 3).
2. The unit/packet `Read first:` paths (`path:a-b`): read those before anything else.
3. The matching skill or reference under `/root/.agents/` (`AGENTS.md` section 8).
4. Owning area/repo: `CODEBASE-ORIENTATION.md` sections 1–2 -> repo `AGENTS.md` at `origin/main` (`git -C /root/workspace/platforms/<repo> show origin/main:AGENTS.md`) -> table start file.
5. Scoped search at `origin/main`: `git -C /root/workspace/platforms/<repo> grep -n '<words>' origin/main -- <dir>`.
6. Design questions (lifecycle, Ontology, Rust, SDD, context governance): `OFFICIAL-DOCS.md` section 4 (`palantir/START.md` and `tools/find.py` for Ontology; ROUTES.md for all other topics) -> `llms.txt` -> `grep`.

## 2. How to read without waste

- Read by line range (`sed -n '<a>,<b>p' <file>`); search files >~300 lines with `grep -n` first; list directories, never read whole.
- Query commands instead of copying files (`ap status --sql-brief`, `ap status --brief`, `ap status --term <word>`, `ONTOLOGY-USE.md` section 2, `ont describe`, `ont action list`, `--help`).
- Read user words in full, never by key alone; cite primary files, not maps/indexes.
- Oversized tool output means the read was too wide — narrow by range or filter.

## 3. Copies that are not current

| Copy | Why stale | Read instead |
| --- | --- | --- |
| Main checkout files `/root/workspace/platforms/<repo>/<path>` | May lag `origin/main` or hold other edits | `git -C /root/workspace/platforms/<repo> show origin/main:<path>` or worktree |
| `text/` and `sources/` in `/root/workspace/external/reference-docs/` | Alternate line numbers / raw downloads | `docs/` or `palantir/` via `OFFICIAL-DOCS.md` section 4 |
| Missing/archived paths (`/root/workspace/archive/INDEX.md`) | Recovery only; carries no live rule | `ap status --brief` |
| Copied instructions/skills in CLI homes | Drift from source | `/root/.agents/` |
| Generated files | Point-in-time snapshots | Owning source |

Current source wins on conflict; report stale copies so they are removed.

## 4. Routing that every model follows

- Lead routes once via full `Read first:` `path:a-b` entries so workers read code/records instead of searching.
- Keep routes <= 3 hops from `AGENTS.md`, full paths (never elided), tables keyed by situation.
- Remove stale copies rather than adding warning prose.
- Route changes pass `evals/routing/` (`evals/README.md`, "The routing suite").

## 5. A task kind no row covers

Follow section 1. If >~15 reads were needed before first effect, report the route (`path:a-b` + situation) so Lead adds one route row or check and a routing eval case.

## 6. Who writes each kind, and how it is read

| Kind | Writer | Read via |
| --- | --- | --- |
| Session transcript & CLI private memory | That CLI | Resume exact ID only; never import another agent's transcript |
| Work state (requests, intents, units, runs, findings, holds, principles) | Lead via `ap request`, `ap intent`, `ap unit`, `ont action apply` (`ONTOLOGY-USE.md`) | `ap status --sql-brief` / `--brief` |
| Contracts (code, specs, schemas, tests) | Implementation owner via review | Current Git revision |
| Operational facts (deployed state, domain records, actions) | Domain owner | Fresh authorized read |
| Semantic narrative memory | Off until deployed (section 8) | — |

Never leave shared decisions only in CLI private memory.

## 7. Which source answers a question

| Question | Authority |
| --- | --- |
| Next action / allowed work | Current user words, `/root/.agents/AGENTS.md`, `ap status --sql-brief` / `--brief` |
| User decisions & rationale | Dated requests, corrections, principles (`ont render`) |
| Program behavior | Current Git source, compiler, tests |
| Lifecycle term meaning | `ap status --term <word>` (`AGENTS.md` section 3) |
| Live operational state | Fresh authorized domain read |
| Authorization | Authenticated policy + task grant (never memory or tags) |
| Uncertain effect / retry safety | Reconcile real target |
| What was explained to user | `ap request` reading (explaining != mastery) |

Current source always beats stale memory; label unknown/stale evidence explicitly.

## 8. Long-term memory

- Keyed, stateful, or owned facts belong in the Ontology store — never duplicated elsewhere.
- Long-term semantic memory is off until deployed anew (`AGENTS.md` section 6): call no memory tool.
- Academy lesson records live in the store's `academy_memory` domain (keeping credentials, answer-key literals, and parent contacts out).

## 9. Lessons and Ontology

- Lessons are `finding` objects (`kind: lesson`, `ONTOLOGY-USE.md` section 4), promoted on verified mechanisms, closed with `prevented_by` when delivered.
- The Ontology engine (`lifecycle-platform` `engine/`) owns source-qualified operational state, actions, and recovery; Git owns engineering originals (code, specs, designs).
