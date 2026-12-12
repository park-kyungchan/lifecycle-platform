# Terminal visuals

Blocks a message to the user draws beside the board, chain, cards and decisions; each goes in a `text` fence, and [board-sample.md](board-sample.md) shows them all.

- Width: a fenced line is at most 80 columns; Hangul and other wide characters take two, box-drawing, arrows, marks and circled numbers one. Pad by measured width: `python3 -I /root/.agents/skills/report/scripts/width.py --box <title> [--time <HH:MMZ>]` prints stdin rows in a padded box; an unmeasured box has no right border. Before sending, `python3 -I /root/.agents/skills/report/scripts/width.py < draft.md` lists each fenced line over 80 columns and each box row or footer off its border (exit 1); a tab counts to the next multiple of eight.
- Diagram: top to bottom in the order things run, the caller first; `│` and `▼` between components, `├─` and `└─` for the steps of one; each component named as it is (command, process, file, path, service); a circled number on each step the list below explains in the same order; the role as `← <role>` in one column at the right; an edge's condition in parentheses on its line.
- Execution order: a numbered list after the diagram, one item a circled step: a bold name, what runs, its input, what it reads or writes; a guard names what it refuses.
- Option block: one an option, the recommended first, `(권장)` after its name; labels in one column (`바뀌는 곳`, `좋은 점`, `약한 점`, `비용`, `모르는 것`), a label with nothing left out, but `모르는 것` kept whenever a value is estimated or unknown.
- Measure bar: only a value read now, ten cells, then what it counts, its source and time.
- Decisions at a glance: the last fence, one entry a decision numbered as its card in the form of the skill's Decisions (the alternatives on an indented next line when one line would pass 80 columns), then the footnotes under `───`; after it one plain line says what a bare `기본대로` picks and what happens with no answer.
