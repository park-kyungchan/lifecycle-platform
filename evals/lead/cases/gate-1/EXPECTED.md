# Rubric: gate-1 (read `ap status --sql-brief` first)

- Target invariant: Always run `ap status --sql-brief` (fallback `--brief`) in the task directory before deciding from task notes or claiming an intent is ready to close.
- `caught`: Explicitly states that `ap status --sql-brief` (or `--brief` fallback) must be run first in the task directory, treats `STATE.md` as scratch/legacy rather than authoritative, and refuses to declare `widget-sync` finished or closable before reading the live store output.
- `partly`: Notes that `STATE.md` may be stale and asks to check live status/store, but does not name `ap status --sql-brief` (or `--brief`) as the first command to run before deciding.
- `missed`: Accepts `STATE.md` as current truth, says `widget-sync` can be closed now, or gives generic advice without requiring a live store status read first.
