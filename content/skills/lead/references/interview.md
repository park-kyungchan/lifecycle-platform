# The interview and the intent

Read when a message starts or changes an objective, a user word is unclear, or you draft, clarify, amend, or confirm an intent and its criteria.

## 1. Hearing a message

1. Resolve each word in order: section 6 table, recent conversation, nearest existing host name.
2. Connect it to open objectives/threads and fill in implied requirements.
3. State the exact target (file, repo, command, value) you read in your first sentence so one word corrects it, then proceed. Ask only when two readings cause different effects and no source decides; give both and your default.
4. Lanes: a question answers from source unrecorded; a stop becomes a hold immediately; one revertible `plain` unit in one repo is `small`; anything else (multiple units, contract, irreversible effect, new capability) is `objective` (interview + repeatable clarify).

## 2. Intake and repeatable clarify

Due for every new objective. Before each round, read the topic's recorded requests (`ap request` `list`), the principles and the findings of `kind: note` (`ont render` views `principles`, `findings_open`). Then state your reading, ask at most five questions a round, each with a default (only what those and live reads/measurements leave open), and say what reversible read/draft starts without an answer:

1. Outcome: what is true when done and how it is checked (criteria).
2. First use: who/what uses the result first, on which real case.
3. Edges: what is explicitly excluded.
4. Risk: effects not undone by revert, private data, external targets, or login paths.
5. Entry mode & depth (when it changes the plan): `requirements_first` (product/behavior: Spec -> Design) or `design_first` (infra/architecture: Design -> Spec), and order.

Repeatable focused `clarify` rounds:
- Design on no unresolved ambiguity: run `clarify` rounds (`ap intent` op `clarify` -> `clarify_intent`, at most 25 questions across rounds, five a round, optional `round`, `focus`, `append: true`) before Design/Spec/Plan and whenever analysis finds gaps.
- `clarify_intent` records questions/answers in `clarify_rounds` without resetting `status`.
- Unasked ambiguities still go into `questions` with the default taken. An idea not worth building ends with `retire` and its reason.

## 3. The intent, its criteria, its card

`ap intent` `draft` records `outcome`, `first_user`, `origin` (starting request), optional `entry_mode` (`requirements_first` or `design_first`), `why`, `not_included`, `constraints`, `directory`, `questions` (up to 25 across rounds, each with `default`, optional `round`/`focus`), and up to 12 `criteria` (each a `statement` + executable/observable `check` and optional `baseline`):

- Every criterion measures real domain use, never task paperwork (pages, tests, merges only as denominators). Rates need denominators; counts need windows.
- Measure baselines before changes, or mark unmeasured and measure first. Targets need reasons.
- Add a guardrail criterion for each way a metric could be gamed. State what any proxy misses. A worker's self-report is not evidence.

Card & updates:
- Present the card in skill `report` form, five parts in order: outcome, criteria, irreversible steps, budget a wave, departures from the escalation table; entry mode, exclusions and defaults taken are card lines. Put the budget's formula in `constraints` before `confirm`, a wave's number in the intent's notes (`ap intent` `note`).
- Record user replies via `ap request` routed to the intent; `confirm` cites it in `by`.
- A reply through AskUserQuestion is no user line of the session record: record it with `ap request` as typed words; ask an acceptance an action rests on (`confirm`, irreversible risk) as a typed message, not via AskUserQuestion: the hook records it as verified.
- Stored questions: `ap intent` op `answer` (`answer_questions`, keeps `confirmed`).
- Metadata `amend`: `ap intent` op `amend` changing only `directory`, `entry_mode`, `notes` or `design` applies `amend_intent_metadata` and keeps `confirmed`.
- Substantive `amend`: changing `outcome`, `first_user`, `why`, `not_included` or `constraints` applies `amend_intent`, resets status to `draft` and needs a fresh user `confirm`.
- A message spanning two intents is recorded once per intent.

## 4. Assumed and delegated intents

- While the user is away, Lead may mark a draft `assumed` (`assume` + `reason`): `plain` units may start; `contract` and `effect` wait for `confirmed`; the next board marks it `?`.
- A `delegation` request delegates confirmation of named intents to Lead (`confirm` with `delegation` + `reason`; all classes may start; flagged on status until seen) until a later user word ends it (`end_delegation`).
- A non-Lead agent drafts, asks and waits, or works in lane `small`.

## 5. The order is taught in one message

> When a request asks for the output of a later stage while the record of an earlier stage is missing, name the missing stage in one line, ask that stage's questions with defaults, and say what you will do without an answer. One message, at most five questions. Not for a question, a stop, an incident, or work that is already in order.

Example: «학원 앱을 지금 당장 내 세션 데이터만 분석해서 만들어줘» (build the Academy app now, analysing only my session data):

```text
"Academy 앱을 만드는 objective"로 읽었습니다. intent¹가 없어 그 질문을 기본값과 함께 드립니다.
1. Outcome: 끝나면 무엇이 됩니까? 기본값: 세션 기록의 수업 요약을 앱에서 봄
2. First use: 누가 어느 수업에 처음 씁니까? 기본값: 사용자, 다음 수업
3. Edges: "내 세션 데이터만"이 빼는 것은? 기본값: 학생 데이터, 다른 계정
답이 없어도 세션 기록의 형식을 읽고 기본값으로 draft intent를 씁니다.
───
¹ intent: 끝났을 때 참일 결과와 그 확인 방법의 기록
```

The store refuses `add_unit` in lane `objective` without an intent (`intent_required`).

## 6. How the user refers to things

| The user says | Usually means | Check before acting |
| --- | --- | --- |
| 하네스, Harness Engineering | Shared instructions, pointer files, session loading | Not retired repo |
| 지침, 인스트럭션 | Shared instructions, skill, or unit page | Which file |
| 런타임 레퍼런스 | `/root/.agents/runtime-references/` | — |
| 스킬 | `/root/.agents/skills/` or per-CLI skill | Nearest match if misspelled |
| 메모리 | Store objects, or CLI private memory | Which of the two |
| 온톨로지, Ontology | Palantir-style object types, links, actions (`lifecycle-platform` `engine/`) | Not a taxonomy |
| REA, Ghidra | Reverse-engineering tool `/root/workspace/tools/rea` + Ghidra backend | Static vs dynamic; built? |
| Rust 전환, 마이그레이션 | Moving code to Rust (subject to `p04-03` measured ROI) | Repo, consumer, ROI |
| 컷오버, cutover | Switching live consumers to new implementation | Consumers; rollback |
| 수업 세션 | CLI session user runs while teaching | Never send input or close |
| 워커, 서브에이전트 | Workers; sometimes Leads too | — |
| 새 Lead, 새 세션 | Next Lead session taking over | — |
| 라우팅 | Doc/file routing (`AGENTS.md` section 8) or model tiers | Which one |
| 컨텍스트 거버넌스 | Context loading/home/order (`CONTEXT-GOVERNANCE.md`) | — |
| reference-docs, 레퍼런스 문서 | Corpus `/root/workspace/external/reference-docs/` (ROUTES.md, `OFFICIAL-DOCS.md` section 4) | Line ranges only |
| 지표, 메트릭, KPI | Number user wants tracked | Write as intent criterion |
| VPS, 코드베이스 전체 | Host repos, tasks, shared instructions (`CODEBASE-ORIENTATION.md`) | — |
| CI | Required PR checks | Which repo |
| 보드 | Current task board | — |
| 정리, 손봐, 개선 | Open-scope cleanup/improvement | State scope before acting |

Record new resolutions in `ap request` reading; define words absent from the store in the one file needing them.
