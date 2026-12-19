# Proposal form

A schema or engine change goes to the user in this form, then ends in one answer line.

## Path

1. A real case and the decision it serves. No case, no change.
2. The proposal below, batched before a wave. The user accepts in a typed message; questions come in a message of their own.
3. A fresh session that did not write the change attacks it.
4. Install from a merged commit.
5. Drill: the user gives 3 to 5 real questions; a fresh agent answers each from the Ontology alone. A miss is a finding.

## Form, version 1

Parts in this order. The Korean words are fixed.

- A. Opening, 1 or 2 sentences, ending "아래 고정 형태(v<n>)로 보시고 <k>가지를 정해 주십시오."
- B. 상황판: fenced `text`, open-right (`┌─ 상황판 · <HH:MMZ>`, or closed via `width.py --box`); row marks `✔`/`◐`/`?`; live numbers.
- C. `## 형태 v<n>: <subject>`, the frame, the steps, ASD-STE100.
- D. **한 줄 요약.** E. **문제.** F. **전체 구조**: a `text` block, `[+] 새로 생김 [~] 다시 만듦 [ ] 그대로`, arrows in call order.
- G. **part별 판정** (`text` rows, no Markdown table). H. **고른 안과 버린 안** (`text` rows, no Markdown table), `path:a-b` per claim.
- I. **트레이드오프.** J. **순서.** K. `───`, then footnotes.

## Versions

| Number | Change |
| --- | --- |
| 1 | Parts A to K. |

## The answer line

The last line of a proposal names the construct, its name, the corpus range and the engine clause. The construct is one of object type, property, link type, action type, function, view, grant, or `none` when it is not Ontology. An interface is named in `name=` with the construct object type. The clause is `engine/specs/ont/<file>.md#R<n>`.

ANSWER construct=<...>; name=<...>; cite=palantir/<path>.md:<a>-<b>; engine=<clause>
