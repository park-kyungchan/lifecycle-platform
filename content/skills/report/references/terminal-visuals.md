# Terminal visuals

All aligned user-facing blocks go in `text` fences ([board-sample.md](board-sample.md)) for uniform rendering across Claude Code, Codex, and Antigravity.

- **Width**: <=80 columns per fenced line (Hangul/wide=2; box/arrow/mark/circled=1). Use `✔ ▶ ? ✖ ◐ ·` only (no emoji). Indent with spaces, not tabs.
- **Check**: `python3 -I /root/.agents/skills/report/scripts/width.py < draft.md` checks 80-col lines and closed box borders (exit 1); check left borders, Markdown tables, and unclosed fences by eye. Note if skipped.
- **Board**: default open right border (`┌─ 상황판 · <HH:MMZ>`, `│ `, `└─`). Closed boxes ONLY via `python3 -I /root/.agents/skills/report/scripts/width.py --box <title> [--time <HH:MMZ>]` (never pad by hand).
- **Layout**: single column only; long URLs/paths/commands on their own line outside the fence (shell commands only may split with `\`); zero Markdown tables anywhere.
- **Diagram**: top-to-bottom execution order (`│`, `▼`, `├─`, `└─`, circled numbers `①②`, `← <role>` right column, edge conditions in parens), followed by a matching numbered execution-order list.
- **Option blocks**: recommended first with `(권장)`; aligned labels (`바뀌는 곳`, `좋은 점`, `약한 점`, `비용`, `모르는 것` — keep `모르는 것` whenever a value is estimated or unknown).
- **Measure bar**: live values only (10 cells + count, source, time).
- **Decisions at a glance**: last fence, numbered to match cards, footnotes below `───`, plus one plain line for bare `기본대로` / no-answer fallback.

## Explanation form

Numbered `## n.` sections: big picture, diagram, execution order keyed to ①②, problem in plain words, card + option blocks per decision, decisions and footnotes at a glance.
