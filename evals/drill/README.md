# The drill

`run` puts a question set to one fresh read-only Claude stage through `ap run` and writes the drill record beside
it: for each question whether it was answered and matched the key, the calls, seconds and context tokens it took,
the manual joins and the first object type, view or function tried. The docstring of `run` holds the whole contract.

    evals/drill/run --questions <file> --out <dir> [--key <file>] [--model opus] \
        [--store-dir /var/lib/ontology-platform/ont/v2] [--account /root/.claude]

- `<file>`: one question a line. `--key`: lines `Q<n> expect: <regex>`, searched in the stage's one-line answer.
- `<dir>`: absent or empty; it receives `prompt.md`, `cwd/`, the stage's `answer.md` and its files, and
  `record.json` and `record.md`.
- The stage is a `reviewer` on `claude` with `permission_mode` `auto` and `limits` `{scratch: <dir>/scratch,
  read_only: [<store-dir>]}`: it sees the store read-only and writes nothing but its scratch. No retry.
- The counts come from the session record of the launch's home, split by the marker calls `: Q<n>` the prompt asks
  for. A run where every store call answered `store_not_found`, or with no marker, is kept and named `invalid`.
- Exit 0 with a record; 2 on usage or a refusal of `ap run` (its error passed on).

Tests: `ci/test_drill.py` (a fake `ap` on `PATH`; no store, no stage).
