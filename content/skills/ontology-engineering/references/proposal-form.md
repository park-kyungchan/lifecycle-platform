# Proposal form

Read this before a schema or engine change goes to the user. Section 1 is the path of the change, section 2 the form the user reads, section 3 its sentences and figure, section 4 the versions of the form.

## 1. The path of a change

1. A real case and its row of the map of its cell, found from palantir/START.md (steps 1 and 2 of the skill's order). No case, no change.
2. The proposal, in the form of section 2. The skill `into` picks the frame: `codebase` for what is, `design-doc` for a proposal, `concept` for a term.
3. The user's acceptance is a typed message of the user. Proposals are batched before a wave, not shown one by one inside it. The questions to the user follow the form as a typed message of their own, apart from it.
4. A fresh session that did not write the change attacks it. The stages and their reviewers come from the member `reviews.models` of the host's policy.
5. The install is from a merged commit, after `git fetch origin`.
6. Drill: the user gives 3 to 5 real questions; a fresh agent answers each from the Ontology alone. Each miss becomes a finding.

## 2. The form, version 1, 2026-12-02

The parts come in this order, A to K. The Korean words are fixed; a `<...>` is filled.

- A. Opening, 1 or 2 sentences: what ended and what is asked. The last sentence: "아래 고정 형태(v<n>)로 보시고 <k>가지를 정해 주십시오."
- B. The figure 상황판, one fenced block of `text`. Its first line: `┌─ 상황판 ─ <UTC time> ─┐`. One row a step: `✔` done, `◐` under way, `?` to decide. A fact carries its number. The last row: `? <what> <k>문항 ← 결정`.
- C. The heading `## 형태 v<n>: <subject>`, then the sentence "`into` format은 `<frame>`, 단계는 `<간단히|자세히>`, 말투는 ASD-STE100입니다."
- D. **한 줄 요약.** One sentence.
- E. **문제.** One scene of a real case as numbered steps, then the one cause.
- F. **전체 구조** (정한 뒤의 모습): one fenced block of `text`; the legend `[+] 새로 생김 [~] 다시 만듦 [ ] 그대로`; the parts ① ② ③; the arrows numbered in call order. Only a changed line carries `[+]` or `[~]`.
- G. **part별 판정**: a table `part | <evaluator> | 최종 | 한 줄 이유`, a row a part of F.
- H. **고른 안과 버린 안**: a table `고른 안 | 버린 안 | 이유`; then a bullet **<claim>의 근거** for each claim, with `path:a-b`.
- I. **트레이드오프**: bullets.
- J. **순서.** The steps of the change, in order.
- K. A line `───`, then the footnotes `¹`, `²`: the term, its definition, an example.

A skeleton of B and F:

```text
┌─ 상황판 ─ <UTC time> ─┐
✔ <step done>: <fact with its number>
◐ <step under way>: <fact with its number>
? <what> <k>문항 ← 결정
```

```text
[+] 새로 생김 [~] 다시 만듦 [ ] 그대로

① <part>  ──1──▶  ② <part>
[ ] <line as it stays>
[~] <line made again>
[+] <new line>      ──2──▶  ③ <part>
```

## 3. Sentences and figure

- ASD-STE100: one statement a sentence; active voice; one word, one meaning; a term as the code writes it (`fresh_until`, `request_id`), defined once in K.
- The proposal names no model.
- A number in B or F is read now from its source: a store, a log, a check's output. The engine has no plan command: the counts of a schema change come from its install into a scratch copy of the store, never from the host's store.
- F shows the structure after the change. A line without a change carries no mark beyond `[ ]`; the reader finds every change by its mark.

## 4. Versions

A new version rewrites section 2 with its number and date and adds a row here; an old row never changes.

| Number | Date | Change | The real output that caused it |
| --- | --- | --- | --- |
| 1 | 2026-12-02 | The first form: parts A to K. | The first proposal of a schema and engine redesign shown to the user: its form, not its verdicts. |
