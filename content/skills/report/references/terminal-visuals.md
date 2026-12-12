# Terminal visuals

Blocks a message to the user draws beside the board, chain, cards and decisions; each goes in a `text` fence, and [board-sample.md](board-sample.md) shows them all. Claude Code, Codex and Antigravity show the same monospace text, so one form serves all three.

- Width: every fenced line, code included, is at most 80 columns; Hangul and other wide characters take two, box-drawing, arrows, marks and circled numbers one. Marks are the skill's own (`✔ ▶ ? ✖ ◐ ·`); no emoji, whose width differs between terminals. A tab counts to the next multiple of eight; indent with spaces.
- Check before sending: `python3 -I /root/.agents/skills/report/scripts/width.py < draft.md` lists each fenced line over 80 columns and each row or footer of a closed box whose right end is not under the top's right corner (exit 1); a left border out of line, a Markdown table, and a box or fence never closed, you check by eye. Fix every line it names; a check not run is said so.
- Board: open on the right by default, `┌─ 상황판 · <HH:MMZ>` on top, `│ ` before each row, `└─` below, so no count of a row can break a border. A closed box only as printed by `python3 -I /root/.agents/skills/report/scripts/width.py --box <title> [--time <HH:MMZ>]` from its rows on stdin; never pad a right border by hand.
- One column only: never set two blocks side by side; a comparison goes one block under the other, or as one row per item with short values.
- Long tokens: a URL, path or command that would pass 80 columns goes on a line of its own outside the fence, in backticks, or in a footnote; a shell command in a fence is split with ` \` at an argument.
- No Markdown table, inside a card or anywhere: rows of a `text` fence with labels in one column, or a list.
- Diagram: top to bottom in the order things run, the caller first; `│` and `▼` between components, `├─` and `└─` for the steps of one; each component named as it is (command, process, file, path, service); a circled number on each step the list below explains in the same order; the role as `← <role>` in one column at the right; an edge's condition in parentheses on its line.
- Execution order: a numbered list after the diagram, one item a circled step: a bold name, what runs, its input, what it reads or writes; a guard names what it refuses.
- Option block: one an option, the recommended first, `(권장)` after its name; labels in one column (`바뀌는 곳`, `좋은 점`, `약한 점`, `비용`, `모르는 것`), a label with nothing left out, but `모르는 것` kept whenever a value is estimated or unknown.
- Measure bar: only a value read now, ten cells, then what it counts, its source and time.
- Decisions at a glance: the last fence, one entry a decision numbered as its card in the form of the skill's Decisions (the alternatives on an indented next line when one line would pass 80 columns), then the footnotes under `───`; after it one plain line says what a bare `기본대로` picks and what happens with no answer.

## Explanation form

An explanation (how a thing works, its architecture, decisions in easier words) opens with numbered `## n.` parts: the big picture, a diagram, the execution order keyed to its ①②, the problem in plain words, a card with option blocks per decision, the decisions and footnotes at a glance. Headings, prose and lists in Markdown; all that aligns in `text` fences.
