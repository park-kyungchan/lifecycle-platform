---
name: report
description: The form of messages to the user: Korean prose keeping English terms; board, cards, decisions and footnotes for status, approvals and design reports; short answers stay short.
---

# Report

Apply section 2 to status updates, approvals, and design reports; short answers follow section 4 (sections 1 and 3 always apply); a format the user or Lead asks for comes first. Explanations follow the explanation form in [references/terminal-visuals.md](references/terminal-visuals.md). Everything not addressed to the user is English only (`/root/.agents/AGENTS.md` section 7).

## 1. Language

- Korean prose keeping every term, name, command, path, and value in original English (`worktree`, `ruleset`, `concurrency group`). No Chinese/Japanese characters.
- Define each new term concretely once in a footnote (section 2): what it is, consists of, does, and a host example.
- Concrete, not figurative: use host paths, commands, and values instead of metaphors.

## 2. Form

Sentence 1 names the exact target (file, repo, command, value) so one word corrects it; answers to questions start with the answer. Sentence 2 names the read/measurement starting now. Then these parts (omit empty ones):

1. **Board**: one box, one row per item (`✔` done, `▶` running, `?` waiting for user `← 결정`, `✖` failed/stopped, `◐` partial, `·` not started) + measured lines with value, source, clock time.
2. **Chain**: dependency tree (`← <item>`) showing where work stands.
3. **Cards**: one per question (`Q`, `A`, `→ 근거` with `path:line`/command/time, `→ 다음`).
4. **Decisions**: `?`, `권장:` (with reason), `대안:` (indent if >80 cols).
5. **Footnotes**: `¹` mark in text; concrete definitions below `───` (no definition inside the text).

A progress board shows what changed, what is not done or not verified, and what you decided and why (with evidence). Monospace terminal: 80 columns max (Hangul=2); aligned blocks in `text` fences, never Markdown tables; open right border unless drawn by `width.py --box`; one blank line between parts. Run `width.py` before sending fenced drafts ([references/terminal-visuals.md](references/terminal-visuals.md), [references/board-sample.md](references/board-sample.md); read both before the first full report of a session).

## 3. Values and evidence

- Never show bare numbers: state what it counts, source, and good direction at first mention.
- Mark current reads vs earlier timestamped values; separate observed delta from estimate; unknown stays unknown. Clock time only.
- Label examples clearly (an example grants no execution authority); separate source facts from inferences; never claim a concept was understood because it was explained; separate documented support, effective config, available tools, execution, and target effect. A timeout or interruption establishes neither; read the target.
- Explain mechanisms with actual components in execution order (input -> executor -> operation -> result, side effects included); version behavior from `--help`/official docs. Never print credentials.

## 4. Length

Short questions get short answers (no forced headings/tables/quizzes). Teaching creates no approval step; do not ask the user to restate. End turns with one line: what is complete, or what is held and next. Standalone HTML only when asked ([references/standalone-html.md](references/standalone-html.md)).
