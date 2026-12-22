# `ap-worker`

`scripts/ap-worker` lets a Lead start Antigravity workers in their own Herdr tabs, wait for their result files, and inspect running workers and account quota. It uses only the Python 3 standard library and stays at or below 150 lines.

## Commands

- `ap-worker start --key K --model M --brief FILE --result FILE [--cwd DIR]`
- `ap-worker wait --keys K,... --timeout S`
- `ap-worker list`

Environment overrides exist for isolated tests: `AP_WORKER_POLICY` (default `/etc/agent-platform/policy.json`), `AP_WORKER_DIR` (default `/var/lib/agent-platform/workers`), `AP_WORKER_WORK_ROOT` (default `/root/workspace/work`), and `AP_WORKER_POLL` (default `2` seconds).

## Requirements

- R1: `start` requires `HERDR_ENV=1` and refuses with exit 2 otherwise, calling no `herdr` command. `wait` and `list` run without `HERDR_ENV=1`.
- R2: `start` reads `AP_WORKER_POLICY` and refuses with exit 2 any model that is absent from `models.allowed`, matches any glob in `models.never`, or contains characters outside `[A-Za-z0-9._-]`.
- R3: `start` refuses with exit 2 an invalid key (must match `[A-Za-z0-9][A-Za-z0-9._-]{0,63}`), a missing or unreadable brief file, an existing result path (including a symlink), or a missing `--cwd` directory.
- R4: `start` refuses with exit 2 when `<AP_WORKER_DIR>/<key>.json` exists and its recorded pane is still present in `herdr pane list`, or when `herdr pane list` fails while that record exists. When the recorded pane is no longer present, `start` may reuse the key.
- R5: `start` opens a new unfocused Herdr tab (`herdr tab create --no-focus`, passing `--workspace` when `HERDR_WORKSPACE_ID` is set), records `key`, `model`, `pane`, `brief`, `result`, `cwd`, and `started_at` in `<AP_WORKER_DIR>/<key>.json`, and runs `AP_REQUEST_SKIP=1 ag-a --model <model> -i "$(cat -- <quoted-brief-path>)"` inside that pane so quotes, backticks, dollar signs, and newlines in the brief or path never break shell quoting.
- R6: After starting `ag-a`, `start` checks for the CLI trust prompt with `herdr pane read` and sends `Enter` only when the resolved working directory is strictly inside `AP_WORKER_WORK_ROOT` (no sibling prefix match) and the visible pane text contains `trust` alongside one of `folder`, `directory`, `workspace`, or `project`. It stops polling if `esc to cancel` appears.
- R7: `wait` reads no pane output and never treats a Herdr pane status such as `idle` or `done` as finished. It blocks without output until every named result file exists, any unfinished worker's pane disappears from `herdr pane list`, or `--timeout` seconds pass. It then prints one line per key with the first line of its result, `GONE (pane <id>)`, or `TIMEOUT (pane <id>)`, exiting 0 only when every result file exists.
- R8: `list` prints one line per recorded worker with its key, model, age, and whether its result file exists, followed by one line per account from `ap status --quota` (or `quota unavailable` when that command fails).
- R9: `ap-worker` never types into, reads, or closes a pane that it did not open during the current `start` call, never calls `herdr pane close`, never reads the brief file's contents, and never prints a brief or credential.
- R10: `scripts/ap-worker` is executable Python 3 using only the standard library and contains at most 150 lines.
