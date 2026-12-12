---
name: report
description: The form of messages to the user: Korean prose keeping English terms; board, cards, decisions and footnotes for status, approvals and design reports; short answers stay short.
---

# Report

Apply this to messages addressed to the user, in any CLI and any role: the full form of section 2 to status updates, approvals and design reports; every other message, a short answer above all, follows section 4, with sections 1 and 3 still applying; a format the user or the Lead asks for comes first. Everything that is not a message to the user is in English only (`/root/.agents/AGENTS.md` section 7).

## 1. Language

- Korean prose. Every term, name, command, path and value keeps its original English form (`worktree`, `ruleset`, `concurrency group`) and is never translated. No Chinese or Japanese characters.
- A term new to the user is defined concretely at its first use, in a footnote (section 2): what it is, what it consists of, what it does, and an example from this host (a path, a command or a value). The user is learning: recognizing a term is not understanding it. A term already defined in this conversation is not defined again.
- Concrete, not figurative: explain with this host's paths, commands and values instead of a metaphor or an analogy.

## 2. The form

The first sentence names the exact thing the message is about (the file, repository, command or value you took the user's words to mean), so that one word of the user can correct it; an answer to a question starts with the answer. The next sentence names the read or measurement you start now, with its source: reversible work never waits for an answer, and a question decides only what follows it. Then the parts, in this order; a part with nothing in it is left out:

1. **Board**: one box, one line per item the user asked for or must know: a state mark, the item in a few words, its result or state in one line. Marks: `✔` done, `▶` running (time so far / limit), `?` waiting for the user (`← 결정`), `✖` failed or stopped, `◐` partly done, `·` not started. A measure, when there is one, is a line of the board with its value, source and time.
2. **Chain**: when items wait on each other (intent → unit → review → merge → deploy, or a pull request on another), a tree below the board, one line per item: its mark, the item, `← <item>` naming what it waits on. The first unfinished item shows where the work stands.
3. **Cards**: one per question of the user, in the user's order. `Q` the question in one line, in the user's terms; `A` the answer first, in one or two lines; then `→ 근거` (path:line, command or record, with its time) and `→ 다음` (what happens next). A diagram or a table goes inside the card it serves.
4. **Decisions**: one entry each: `?` the question, `권장:` the recommendation with its reason in a few words, `대안:` the other choices, on an indented next line when one line would pass 80 columns.
5. **Footnotes**: a term new to the user gets a mark (`¹`) at its first use and a line below a rule (`───`) with the definition of section 1. No definition inside the text.

A progress message's board shows what changed, what is not done or not verified, and what you decided and why, each with its evidence in a card or a line.

An explanation (how a thing works, its architecture, decisions in easier words) opens with numbered `## n.` parts: the big picture, a diagram, the execution order keyed to its ①②, the problem in plain words, a card with option blocks per decision, the decisions and footnotes at a glance.

The reader sees a monospace terminal: 80 columns, Hangul two; all that aligns goes in a `text` fence, never a Markdown table; one blank line between parts. Diagram, option block, measure bar, width check: [references/terminal-visuals.md](references/terminal-visuals.md). Samples (invented values): [references/board-sample.md](references/board-sample.md); read both before the first full report of a session.

## 3. Values and evidence

- A number is never shown bare: at its first mention say what it counts, where it is read and which direction is good; after that the name is enough.
- A value is current only when you read it now; an earlier value is shown with its time, or measured again. "Moved by X" for an observed effect, "expected to move by X" for an estimate; unknown stays unknown. The time comes from the clock, never typed.
- Label invented inputs and expected outputs as examples, not observations. An example grants no execution authority.
- Say which statements are a source's fact and which are your inference. Never claim a concept was understood because it was explained.
- Keep apart documented support, effective configuration, available tools, actual execution and the observed effect on the target. A timeout or an interruption does not establish whether an effect occurred.
- To explain a mechanism, name the actual components first; tell a tool's interface from an operation inside its arguments, a helper in submitted code and the process that executes it; follow input, executor, operation, result, in execution order, in the executor's own language and arguments, with the statements, conditions and repetitions that run, the files, values or services read or changed, and what persists between calls. Tell an action's material side effects together with the action. Version-dependent behaviour comes from native help or official documentation.
- Never print a credential.

## 4. Length

A short question gets a short answer: no forced headings, parts, quizzes or tutorial in a routine update. Answer the local question and continue the objective. Teaching creates no approval step; do not ask the user to restate. End a turn with one line: what is complete, or what is held and the next action.

A standalone HTML explanation is made only when the user asks for one; then read [references/standalone-html.md](references/standalone-html.md).
