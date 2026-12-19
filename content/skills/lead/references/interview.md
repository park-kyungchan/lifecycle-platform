# The interview and the intent

Read when starting/changing an objective, clarifying a user word, or drafting/clarifying/amending/confirming an intent.

## 1. Hearing a message

1. Resolve each word: section 6 table, recent conversation, nearest host name.
2. Connect to open objectives and implied requirements.
3. State exact target (file, repo, command, value) in sentence 1 so one word corrects it; proceed reversibly. Ask only when two readings cause different effects and no source decides (give both + default).
4. Lanes: question = source-only; stop = hold at once; one revertible `plain` unit in one repo = `small`; else (multi-unit, contract, irreversible, new capability) = `objective`.

## 2. Intake and repeatable `clarify`

Due for every new objective. Read topic's requests (`ap request` JSON `op: list`), `principles`, and `findings_open` (`ont render`). Ask <=5 questions per round, each with a default, and state what reversible read/draft starts without an answer:
1. **Outcome**: what is true when done and how checked.
2. **First use**: who uses it first, on which real case.
3. **Edges**: what is excluded.
4. **Risk**: irreversible effects, private data, external targets, login paths.
5. **Entry mode & depth**: `requirements_first` (Spec -> Design) or `design_first` (Design -> Spec).
6. **Ontology**: recurring decision, answering store call, or gap unit.

Run repeatable `clarify` (`ap intent` JSON `op: clarify` -> `clarify_intent`, optional `round`, `focus`, `append: true`) before Design/Spec/Plan and whenever analysis finds gaps; does not reset `status`. Unasked ambiguities go into `questions` with defaults taken. End dead ideas with `retire` + reason.

## 3. Intent, criteria, card

`ap intent` JSON `op: draft` records `outcome`, `first_user`, `origin`, optional `entry_mode`, `why`, `not_included`, `constraints`, `directory`, `questions` (<=25, each with `default`), and <=12 `criteria` (`statement` + executable `check` + optional `baseline`).

- Criteria measure real domain use (never paperwork counts alone). Rates need denominators; counts need windows; measure baselines before changes (or mark unmeasured and measure first); targets need reasons; add one guardrail criterion per way a metric could be gamed and state what any proxy misses. Self-reports are not evidence.
- Card (`report` form, 5 parts): outcome, criteria, irreversible steps, budget/wave, escalation departures (+ entry mode, exclusions, defaults taken). Budget formula in `constraints` before `confirm`; wave number in `notes` (`op: note`).
- Record user replies via `ap request` routed to the intent; `confirm` cites it in `by`. AskUserQuestion leaves no user line in the session record (record via `ap request` as typed words); ask action-backing acceptances (`confirm`, irreversible risk) as **typed messages** (hook verifies), never via AskUserQuestion.
- `op: answer` keeps `confirmed`. Metadata-only `op: amend` (`directory`, `entry_mode`, `notes`, `design`) keeps `confirmed`. Substantive `op: amend` (`outcome`, `first_user`, `why`, `not_included`, `constraints`) resets to `draft` and needs fresh `confirm`. Record multi-intent messages once per intent.

## 4. Assumed and delegated intents

- While user is away, Lead may set `assume` + `reason`: `plain` may start; `contract`/`effect` wait for `confirmed`; next board marks `?`.
- A `delegation` request delegates confirmation (`confirm` with `delegation` + `reason`; all classes may start; flagged until seen) until `end_delegation`. Non-Lead agents draft/wait or use lane `small`.

## 5. Stage-skipping rule

> When a request asks for the output of a later stage while an earlier stage's record is missing, name the missing stage in one line, ask its questions with defaults, and state your fallback (one message, <=5 questions; not for questions, stops, incidents, or work in order).

The store refuses `add_unit` in lane `objective` without an intent (`intent_required`).

## 6. Common user terms

| Term | Means | Check |
| --- | --- | --- |
| 하네스, 지침, 런타임 레퍼런스, 스킬 | `/root/.agents/` (`AGENTS.md`, `runtime-references/`, `skills/`) | Source file, not pointer |
| 메모리 | Store objects vs CLI private memory | Which of the two |
| 온톨로지 | Palantir-style objects/links/actions (`lifecycle-platform` `engine/`) | Not taxonomy |
| REA, Ghidra | `/root/workspace/tools/rea` + Ghidra | Static vs dynamic |
| Rust 전환 | `p04-03` measured ROI migration | Repo, consumer, ROI |
| 컷오버 | Switch live consumers | Consumers; rollback |
| 수업 세션 | Live teaching CLI session | Never send input or close |
| 라우팅 | File routing (`AGENTS.md` section 8) or model tiers | Which one |
| 컨텍스트 거버넌스 | `CONTEXT-GOVERNANCE.md` | — |
| reference-docs | `/root/workspace/external/reference-docs/` (ROUTES.md, `OFFICIAL-DOCS.md` section 4) | Line ranges only |
| 워커/새 Lead | Workers/Leads; next Lead session taking over | — |
| 지표/KPI, CI, 보드 | Intent criterion / required PR checks / task board | KPI: write as criterion; CI: which repo |
| VPS, 정리/개선 | `CODEBASE-ORIENTATION.md` / state scope before acting | Confirm scope |

Record new resolutions in `ap request` reading; define missing terms in the one file needing them.
