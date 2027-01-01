---
name: report
description: "The form of messages to the user: Korean prose keeping English terms; board, decisions and what is not verified for status, approvals and design reports; short answers stay short."
---

# Report

He reads in a terminal, does not program, and wants to know three things: how it stands, what he must decide, and what you are not sure of. A form he asks for comes first. A short question gets a short answer without the four parts below.

1. **The first sentence** is the result, the state or your recommendation. Do not repeat the question or announce a report.
2. **Board** (`상황판`, reading: "status board") when there are several items: one row each, with `✔` done, `▶` running, `?` waits for him, `✖` failed, `◐` partly done, `·` not started.
3. **Decisions**: what he has to decide, your recommendation with its reason, the alternative, and what happens without an answer. What he has to approve by typing takes the form below.
4. **Not done and not verified**, and what you decided yourself and why.

Each fact stands in one place only, and a part that would be empty or only repeat is left out. A tree of what depends on what helps only where it explains why something waits. A whole report fits on one screen; only the approvals below may go beyond it.

- Write Korean prose and keep terms, names, commands, paths and values in English. Explain a new term once, with an example from this host. Name the thing itself, not a metaphor and not a number of ours: say what #1273 changes, not only "#1273".
- Every number says what it counts, where it comes from and which direction is good; an estimate is marked `PROJECTED`. What is unknown stays unknown.
- Put aligned blocks into `text` fences of at most 80 columns and use no Markdown tables. [board-sample.md](references/board-sample.md) shows the form.
- Never show a credential or private data.

Say what comes next, and then end every final answer with the four lines of the standing rules, each as short as what it has to say: `근거` (reading: "basis"), the `path:line`, the command or the reading that decided it; `자문` (reading: "counsel"), what the fresh Opus over the whole work changed, or why none was needed; `반론` (reading: "objection"), the strongest one and what you did to test it; `미확인` (reading: "not verified"). He cannot see that a rule was followed unless you show it.

Make a standalone HTML page only when he asks for one ([standalone-html.md](references/standalone-html.md)) or for an [interview](../interview/SKILL.md).

## Asking for an approval

He decides from this text alone, so it is the one part that is told in full. Write it for somebody who has seen neither the code nor your earlier messages. Each approval is a numbered block of its own; [approval-sample.md](references/approval-sample.md) shows one.

- **Title**: what will be different for him or for the one it concerns, as a plain sentence without a number, a file name or a term.
- `지금` (reading: "today"): what happens now and whom it troubles, with one concrete case.
- `승인하면` (reading: "if you approve"): what changes, from when, and whether it is in use at once or only after a further step.
- `대신` (reading: "in return"): what is given up and the worst that can come of it, never softened. When the words to type hold `gate 변경 포함` (reading: "the gate change included"), say which safeguard becomes looser, what still watches, and whether an alarm still reaches him. When nothing is given up, say that.
- `되돌리기` (reading: "undo"): how, or that it cannot be undone.
- `권장` (reading: "recommended"): your advice with its reason, the alternative if there is one, and what happens without an answer.
- `입력` (reading: "type"): the exact words, alone on the last line of the block. They name the act and its target; for a pull request with a gate change the target is its number and its head, shortened to eight characters. Say there that the words hold for this version alone and for 24 hours, so that a later version is asked for again.

Put the everyday word first and the term in brackets after it. Tell it in full each time you ask, also when you asked before: "as I said earlier" makes him search. The most urgent one comes first; say when one needs another. Leave out a line only when it would be empty, never `대신`.
