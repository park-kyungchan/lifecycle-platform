# Context governance

Decide what context to load, which source is authoritative, and who writes each record. Strategic 3-SSoT discipline lives in `/root/.agents/skills/forest-keeper/SKILL.md`. Handoffs: `CONCURRENT-WORK.md`.

## 1. Loading order

Stop at the first step that answers:
1. `ap status --brief` in task dir (`--sql-brief` for the whole host).
2. Unit/packet `Read first:` paths (`path:a-b`).
3. Matching skill/reference under `/root/.agents/` (`AGENTS.md` section 8).
4. Repo `AGENTS.md` at `origin/main` (`git -C /root/workspace/platforms/<repo> show origin/main:AGENTS.md`) via `CODEBASE-ORIENTATION.md`.
5. Scoped search: `git -C /root/workspace/platforms/<repo> grep -n '<words>' origin/main -- <dir>`.
6. Design questions: `OFFICIAL-DOCS.md` section 4 (`palantir/START.md` + `tools/find.py` for Ontology; ROUTES.md for all else).

## 2. Reading without waste

- Read by line range (`sed -n '<a>,<b>p' <file>`); `grep -n` files >~300 lines first; list dirs, never read whole.
- Query live store (`ap status --sql-brief`, `ap status --brief`, `ap status --term <word>`, `ONTOLOGY-USE.md` section 2, `ont describe`, `ont action list`, `--help`) instead of copying files.
- Read user words in full; cite primary files, not maps. Oversized output means narrow the filter/range.

## 3. Stale copies to avoid

- Main checkout files `/root/workspace/platforms/<repo>/<path>` lag `origin/main` -> use `git -C /root/workspace/platforms/<repo> show origin/main:<path>` or a worktree.
- Corpus `text/` and `sources/` -> use `docs/` or `palantir/` via `OFFICIAL-DOCS.md` section 4.
- `/root/workspace/archive/INDEX.md` -> recovery only, no live rule.
- Copies in CLI homes -> `/root/.agents/` is canonical. Generated files -> owning source.

## 4. Routing discipline

Lead routes once via full `Read first:` `path:a-b` entries (<=3 hops from `AGENTS.md`, full paths, never elided). Remove stale copies rather than adding warnings. Route changes pass `evals/routing/` (`evals/README.md`, "The routing suite"). If >~15 reads precede first effect, report the route for a routing eval case.

## 5. Authorities and writers

- **Next action / allowed work**: current user words, `/root/.agents/AGENTS.md`, `ap status --sql-brief` / `--brief`.
- **Work state**: Lead writes via `ap request`, `ap intent`, `ap unit`, `ont action apply` (`ONTOLOGY-USE.md`); read via `ap status` / `ont render`.
- **User decisions & principles**: `ont render <<< '{"view":"principles"}'` and dated requests.
- **Program behavior / contracts**: current Git source, compiler, tests.
- **Operational state**: fresh authorized domain read.
- **Authorization**: authenticated policy + task grant (never memory or tags).
- **Session transcripts & private memory**: owning CLI only; resume exact ID; never import another agent's transcript or leave shared decisions only in private memory.
- **Uncertain effect / retry safety**: reconcile the real target before retrying. Current source always beats stale memory; label unknown or stale evidence explicitly.
- **Long-term semantic memory**: off until deployed anew (`AGENTS.md` section 6); call no memory tool. Academy records live in `academy_memory` (no credentials, answer keys, or parent contacts).

## 6. Lessons and Ontology

Lessons are `finding` objects (`kind: lesson`, `ONTOLOGY-USE.md` section 4), promoted on verified mechanisms and closed with `prevented_by`. The Ontology engine owns source-qualified operational state, actions, and recovery; Git owns engineering originals (code, specs, designs).
