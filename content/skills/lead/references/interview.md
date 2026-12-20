# The interview and the intent

Read when clarifying a user word or drafting/clarifying/amending/confirming an intent.

## 1. Hearing a message

1. Resolve words (section 6, recent context, nearest host name); link to open objectives.
2. State exact target in sentence 1; proceed reversibly. Ask only when two readings cause different effects and no source decides (give both + default).
3. Lanes: question = source-only; stop = hold; one revertible `plain` unit = `small`; else = `objective`.

## 2. Intake and repeatable `clarify`

Recon first: run `ap status --sql-brief`, `ap deliver plan <<< '{}'`, `ont render` (`principles`, `findings_open`), and `ap request` (`op: list`); never ask what live store/source answers.
Canonical `focus` (in `questions[].focus`): `niche_problem | host_lifecycle | edge_failure | ontology_fit | criteria_lock | other` (axis defs in specs).
Risk (irreversible effects, private data, external targets, login paths) is always asked under `edge_failure`.
Satisfy each axis via user Q, `[recon:<path:line>]`, or `n/a: <reason>`; tag provenance (`owner`, `default_taken`, `recon`, `delegated`; defs in specs).
Mode branch: `requirements_first` locks criteria & Spec before Design;
`design_first` runs recon & Design before Spec, clarifying unresolved deltas only.
Short-reply & exploratory rule:
- Round count is an upper bound (min 1 message with defaults for all axes, <=5 questions per round).
- `"기본대로"` records remaining axes as `[default_taken]` and proceeds within reversible scope.
- Exploratory conversation has no round cap and tracks axis coverage only.

Run repeatable `clarify` (`op: clarify`, `questions[].round`/`focus`, optional `append: true`) before Design/Spec/Plan; keeps `status`. Unasked ambiguities go into `questions` with defaults taken. End dead ideas via `retire` + reason.

## 3. Intent, criteria, card

`ap intent` JSON `op: draft` sets `outcome`, `first_user`, `origin`, optional `entry_mode`, `why`, `not_included`, `constraints`, `directory`, `questions` (<=25), <=12 `criteria` (`statement`, `check`, optional `baseline`). Full field bounds: specs pointer below.

- Criteria measure domain use (rates need denominators; counts need windows; measured baseline; targets need reasons; one executable guardrail per gaming path, distinct from functional check + breach baseline; state what any proxy misses); never self-answer. Self-reports are not evidence. Never print or write credentials or sensitive PII.
- Card (5 parts): outcome, criteria, irreversible steps, budget/wave, escalation departures (+ entry mode, exclusions, defaults taken). Budget formula in `constraints` before `confirm`; wave in `notes`.
- Record user replies via `ap request` routed to the intent; ask `confirm` and irreversible acceptances as **typed messages** (hook verifies), never AskUserQuestion.
- `op: answer` and metadata-only `op: amend` (`directory`, `entry_mode`, `notes`, `design`) keep `confirmed`; substantive `amend` resets to `draft` and needs fresh `confirm`. Record multi-intent messages once per intent.

## 4. Assumed and delegated intents

- While user is away, Lead may set `assume` + `reason`: `plain` starts; `contract`/`effect` wait for `confirmed` (board marks `?`).
- A `delegation` request lets Lead `confirm` (`delegation` + `reason`; all classes may start; flagged until seen) until `end_delegation`. Non-Leads draft/wait or use lane `small`.

## 5. Stage-skipping rule

> When a request skips an earlier stage's record, name it in one line, ask its questions with defaults, and state fallback (one message, <=5 questions; not for questions, stops, incidents, or ordered work).

`add_unit` in lane `objective` refuses without an intent (`intent_required`).

## 6. High-risk Korean host terms

- `메모리`: store objects vs CLI private memory (ask which).
- `온톨로지`: Palantir-style objects/links/actions (`engine/`), not taxonomy.
- `수업 세션`: live teaching CLI session; never send input or close.
- `라우팅`: file routing (`AGENTS.md` section 8) vs model tiers.
- `컷오버`: switch live consumers (verify consumers + rollback).
- `지표/KPI`: write as intent criterion (denominator + window).

Full 13-row glossary and provenance definitions: `git -C /root/workspace/platforms/lifecycle-platform show origin/main:specs/ap/intent.md`. Record new resolutions in `ap request` reading.
