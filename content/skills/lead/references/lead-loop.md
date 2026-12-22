# Running `lead-loop`

`lead-loop` carries delegated pull requests across declared repositories and text studies in one transient systemd unit per task directory. It invokes `lead-review` for cross-family reviews, runs at most one review at a time across the host, tells workers not to wait for hosted checks after pushing, asks the Lead on a third repair or a guarded-file overlap, and finishes accepted pull requests through `ap merge request`. It never calls `ap merge approve`.

## Start

Start one loop unit for the task directory, then add items or take over an existing list.

```bash
lead-loop start --dir <task-dir> [--session <id>] [--workspace <id>] [--floor <percent>]
lead-loop add <key> --dir <task-dir> --repo <owner/name> --clone <clone-dir> --goal <goal-file> --intent <intent-key> --wt <wt-name> --model <model> --author <family> --brief <brief-file> [--again <basis>] [--skip <data-file>]
lead-loop add <key> --dir <task-dir> --kind text --brief <brief-file> --model <model> --author <family> [--quiet]
```

Items of another declared repository use the same loop with `--repo`, `--clone`, and `--goal` named on each item; no second script is needed.

To take over a legacy running list (`agy/items.json`) once, run `import` before or after `start`. It reads the source file without modifying it, skips closed rows and already-imported keys, preserves open panes, repair rounds, reviewed heads, timestamps, `--again` bases, and open asks, and parks held items as asks.

```bash
lead-loop import <source-items-json> --dir <task-dir> --repo <owner/name> --clone <clone-dir>
```

Any review already running from an earlier loop is detected across systemd units, running review processes, the host review lock, and the store, and is never started a second time or abandoned.

## Wait and answer

Block in one call until an item asks for a judgement or every item finishes, inspect state with `status`, and answer asks with `answer`.

```bash
lead-loop status --dir <task-dir>
lead-loop wait --dir <task-dir> [--timeout <seconds>]
lead-loop answer <key> ["<order>"] [--again "<basis>"] [--drop] --dir <task-dir>
lead-loop answer _loop --dir <task-dir>
```

When a closed merge ends with `needs_approval`, `lead-loop` writes both sides of every overlapping file into `<task-dir>/loop/overlap-<pr>-<head>.md` and parks an ask naming that file. Read both diffs yourself, judge whether they contradict, run `ap merge approve` or withdraw as warranted, and then clear the ask with `lead-loop answer <key>`.

## Stop

Stop the loop unit cleanly with `stop`. Stopping the unit does not kill already-running worker panes or in-flight reviews.

```bash
lead-loop stop --dir <task-dir>
lead-loop status --dir <task-dir>
```

On a user stop, run `lead-loop stop --dir <task-dir>` first, then verify whether any `lead-review-*` unit or worker pane is still running before closing or reporting.

## Hand over

State lives in `<task-dir>/loop/items.json`, `<task-dir>/loop/meta.json`, and the store, so the loop unit may stay running across Lead session hand-overs unless the user ordered a stop. Before ending a session, record the task directory, open asks, and anything not yet verified in the intent with `ap intent`. The next Lead session resumes by reading `ap status --brief`, checking `lead-loop status --dir <task-dir>`, and blocking on `lead-loop wait --dir <task-dir>`.
