# The road: from words to one architecture

Six steps (two drafts, judge, late wishes, one architecture, native, level below), each run a fresh Opus 5.6 that sees only its prompt. It proposes; you decide and write [the table](../architecture.md). It serves a new program, a new system that decides something, or the rows marked for a change; everything else goes without it.

## Before the first run

Make `research/road-<date>/` in the task directory. What you write, each filled prompt and each answer stay there, and a later change of a row starts from there. The records of the runs lie under their trace ids. You write:

- **words**: all his words on this program, verbatim, with an English reading: a copy made for these runs, which cannot read the store; names of pupils, parents and customers are replaced by roles. **people**: who they are and their week, the kinds of facts, the walls outside, the numbers today. Roles instead of names, no answer of yours, no name of a part that exists. Walls (a statute, a licence, a price) are read at their source; what you do not know is marked unknown.
- **present**, only for something that runs. **sealed**: what you and your predecessors already expect the road to find. Both are written before the first run and go into no draft.
- **The two readings** (not yet tried): two runs with `words` alone and "For each word here that can mean things of quite different size or kind, say in a line what you take it to mean, who is served first, and what you would therefore not build. Read no files." Where they differ, ask him with your default; wave 1 does not wait.

## One run

The program [road](../../scripts/road) fills the prompts and runs them, in the background: `road waves <dir>` for waves 1 to 3, `road below <dir>` for the level below (it wants `architecture.md` and `pair.json`, whose keys its help names). The native and every trial you run by hand: a prompt file holds a note for you and, below each `## run:`, one prompt; replace every `{{slot}}` by the text or the answer of that name (`{{order}}` is the filled prompt of draft A), write the result to `<run>.prompt.md`, and:

```bash
ap-adhoc-run --runtime claude --model opus --effort medium --task design --role counsel --timeout 900 \
  --trace-id <program>-road-<date>-<run> --prompt-file <run>.prompt.md --out <run>.out.md
```

The skill [claude-print](../../../claude-print/SKILL.md) says what a failed or cut answer looks like. The run stands in an empty directory. Give no `--read-dir`, except to the native: what a run may know is what its prompt holds.

| Wave | Runs at once | Sees | Never sees |
| --- | --- | --- | --- |
| 1 | [draft-a](draft-a.md) | words, people | the method, draft B, present, sealed |
| 1 | [draft-b](draft-b.md) | the same, and the method | the rest of architecture.md, draft A, present, sealed |
| 1 | [wishes](late-wishes.md) | words | everything else |
| 2 | [judge](judge.md); [prices](late-wishes.md) | both drafts; for prices the wishes too | who wrote which, present, sealed |
| 3 | [one-architecture](one-architecture.md) | all of the above | present, sealed |
| 4 | [native](native.md), if something runs | words, the architecture, present | sealed |
| 5 | [level-below](level-below.md): seam, two systems, reader, ruling | what its note says | present, sealed |

Read the prompts of A and B once before they start (`road prompts <dir>` only writes them): neither holds a line of the other's extra, of present or of sealed. The program finds only a sealed line of more than 60 characters copied whole. After wave 3 open sealed: what the road found alone, what it missed, what it found that nobody expected. After the native you decide each objection; what the ruling changes goes up into the whole. Then write table.json, hold it against "What cannot be added later", and show the owner one page: what it is for, what must never happen, the errands only he can run. You do not wait for his yes for what can be undone; a door, a payment, new people, a real store's schema and a move or deletion of real data wait for it.

**The trial of the dearest unknown** (an outside part, the ceiling of one grain, a quality) is made by Opus beside the waves; the judge's word on where the difficulty lies says which it is, and its number goes into the architecture before wave 5. Where it needs an account that only the owner can open, that leads his errands, and a stand-in serves meanwhile.

On 2026-12-30, on paper, waves 1 to 3 cost about 1.6 USD and 8 minutes, wave 5 about 3.3 USD and 15 minutes. On the first real program (a school for music and art, 90 kB of words and people) waves 1 to 3 with the third arm took 13 minutes.

## The third arm

[third-arm.md](third-arm.md) is the cheap rival: draft A, a picky critic, a second pass. It tests the road, not your program: run it only when your order says so. In the trials the whole road won all 8 readings on two programs, and lost both on a third where the late wishes had been left out; on the first real program it won both, 65 % sure, and took five points over from its rival; all of it on paper, judged by the model that wrote it. The judge compares both, once in each order; you count what each found of sealed. If it ties, the road goes and the third arm stays: report it.
