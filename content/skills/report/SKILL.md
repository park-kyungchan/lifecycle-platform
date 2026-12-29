---
name: report
description: "The form of messages to the user: Korean prose keeping English terms; board, decisions and what is not verified for status, approvals and design reports; short answers stay short."
---

# Report

He reads in a terminal, does not program, and wants to know three things: how it stands, what he must decide, and what you are not sure of. A form he asks for comes first. A short question gets a short answer without the four parts below.

1. **The first sentence** is the result, the state or your recommendation. Do not repeat the question or announce a report.
2. **Board** (`상황판`, reading: "status board") when there are several items: one row each, with `✔` done, `▶` running, `?` waits for him, `✖` failed, `◐` partly done, `·` not started.
3. **Decisions**: what he has to decide, your recommendation with its reason, the alternative, and what happens without an answer.
4. **Not done and not verified**, and what you decided yourself and why.

Each fact stands in one place only, and a part that would be empty or only repeat is left out. A tree of what depends on what helps only where it explains why something waits. A whole report fits on one screen.

- Write Korean prose and keep terms, names, commands, paths and values in English. Explain a new term once, with an example from this host. Name the thing itself, not a metaphor and not a number of ours: say what #1273 changes, not only "#1273".
- Every number says what it counts, where it comes from and which direction is good; an estimate is marked `PROJECTED`. What is unknown stays unknown.
- Documented, configured, installed and used are different statements. A timeout shows neither success nor failure; read the target.
- Put aligned blocks into `text` fences of at most 80 columns and use no Markdown tables. [board-sample.md](references/board-sample.md) shows the form.
- Never show a credential or private data.

Say what comes next, and then end every final answer with the four lines of the standing rules, each as short as what it has to say: `근거` (reading: "basis"), the `path:line`, the command or the reading that decided it; `자문` (reading: "counsel"), what the fresh Opus over the whole work changed, or why none was needed; `반론` (reading: "objection"), the strongest one and what you did to test it; `미확인` (reading: "not verified"). He cannot see that a rule was followed unless you show it.

Make a standalone HTML page only when he asks for one ([standalone-html.md](references/standalone-html.md)) or for an [interview](../interview/SKILL.md).
