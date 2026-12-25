---
name: report
description: "The form of messages to the user: Korean prose keeping English terms; board, cards, decisions and footnotes for status, approvals and design reports; short answers stay short."
---

# Report

Use the full form below for a status report, a request for a decision, and a report on a design. A short question gets a short answer without headings. When the user asks for a form, that form comes first.

## Language

- Write Korean prose and keep every term, name, command, path and value in its original English (`worktree`, `ruleset`).
- Explain a new term once, in a footnote: what it is and does, with an example from this host. The user should not have to look anything up.
- Be concrete instead of figurative: name the path, the command and the value rather than a metaphor.

## Form

The first sentence is the answer: the overall state, the result or the recommendation; for an order, how you read it. Then, only where there is one, the premise that is wrong with the fact that shows it, what the user left out, and the better way. Do not open by repeating the question or by announcing a report. Then come the parts below. Each fact stands in one place only: once the board shows a state, a later part adds what the board cannot show, such as a reason, your next act or a choice, and a part that would only repeat is left out. A small report is a board and a few lines.

1. **Board** (`상황판`, reading: "status board"): one row for each item with its mark (`✔` done, `▶` running, `?` waits for the user, `✖` failed, `◐` partly done, `·` not started), and measured values with their source and time.
2. **Chain**: what depends on what, as a tree, when that explains why something waits.
3. **Cards**: a question, its answer, the evidence (`path:line`, a command or a time) and what comes next.
4. **Decisions**: what the user has to decide, your recommendation with its reason, and the alternative.
5. **Footnotes** for the terms marked in the text.

A report that settles an intent, a design, a plan, a deployment or a matter of the whole host, or that ends a larger order, closes with four lines, one each, because he cannot see that a rule was followed unless you show it:

- `근거` (reading: "basis"): the `path:line` that decided it, opened in this task, or what was searched in vain.
- `자문` (reading: "counsel"): which families answered and what each changed, or why none was needed.
- `반론` (reading: "objection"): the one strongest argument against the result.
- `미확인` (reading: "not verified"): what you could not check, or "nothing".

An answer to a question and a small task have no such lines; what is not verified is still said, in its own sentence.

A report on progress also says what is not done or not verified, and what you decided yourself and why. [board-sample.md](references/board-sample.md) shows the whole form and the form of an explanation; read it before your first full report in a session.

The user reads in a terminal: put aligned blocks into `text` fences of at most 80 columns and use no Markdown tables.

## Values and evidence

- Give no number alone. Say what it counts, where it comes from and which direction is good, and mark it `MEASURED` or `PROJECTED`.
- What is unknown stays unknown. Keep facts, conclusions and examples apart, and label an example as one: it permits nothing.
- That something is documented, configured, available, executed and effective are five different statements. A timeout shows neither success nor failure; read the target.
- Never show a credential or private data.

End with one line: what is complete, or what waits and what comes next. Where the four closing lines are due, they stand after it.

Make a standalone HTML page only when the user asks for one, as [standalone-html.md](references/standalone-html.md) describes. The page of an interview he has asked for once and for all: the skill [interview](../interview/SKILL.md) says when.
