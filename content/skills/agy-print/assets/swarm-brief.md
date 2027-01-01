# Swarm brief

Copy this file to `swarm.brief.md` in a new directory. Fill every `<...>` before you start.

## Outcome
<One or two sentences: what file is written in `draft/` and what it proves.>

## Why
<One sentence: the decision or job that uses this draft.>

## Sources
Copy every source into `src/`. The swarm sees only this directory.
- `src/<file>` — raw record | somebody's claim: <what it is>.
- `src/guide.md` — how to work: a copy of `/root/workspace/external/reference-docs/anthropic/writing/blog/getting-the-most-out-of-opus-5-6.md`.
  It was written for Claude; its way of working holds for you too: the whole outcome, a way to check it yourself, how much checking is enough.
Never put a credential, or a worktree, clone or old branch of a repo that ever held pupils' data, into `src/`. Pupils' data goes in only for the work of the two schools, and never the health or allergies of a child of the music and art school (skill `agy-print`, "What any Gemini worker may see").

## Never
- Do not touch any file outside this directory or edit anything in `src/`.
- Do not invent a result when a file or command fails, is empty, or is cut.
- Do not treat a claim in a source as fact until the verifier checks it.
- <Add task-specific limits.>

## First
You (coordinator) and `verifier` read `src/guide.md` once before the first act. Give each worker the outcome of its piece and the way it is checked, not a list of steps.

## Judged by
<How the verifier checks the draft: sample size, seed, real command if one exists, and what must match.>

## Limits
- Workers: only on `gemini-helium-high`.
- You (coordinator) and `verifier`: only on `gemini-4-neon-high`.
- No narrator. No commit, push, PR, message, or store write.

## Roster
Two to four workers on `gemini-helium-high`. Each worker owns separate output files.
- `<worker-1>` (`gemini-helium-high`): writes `draft/<part-1>`.
- `<worker-2>` (`gemini-helium-high`): writes `draft/<part-2>`.

## Verifier
`verifier` (`gemini-4-neon-high`) starts only when the draft is whole.
- Reads the draft and `src/`, never a worker's reasoning.
- Recomputes a random sample by another way and tries the real tool where one exists.
- Writes `draft/verdict.json` with `file`, `sha256`, `seed`, `sample`, `stands`, and `refuted`.
- Each mend to the draft needs a new verdict over the new bytes.

## Wrong
If a sentence of this brief is false, append to `draft/wrong.md` and go on if the outcome still stands:
`WRONG {"sentence":"<exact sentence>","seen":"<what you saw>"}`
