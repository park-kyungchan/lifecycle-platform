# The call log of `ap`

Purpose: record which known verbs, sub-words and option names are called, so unused ones can be deleted.
## Requirements
- R1: Each call of `ap` with a known verb appends one line `{"at","verb","word","options","session"}` to `/var/lib/agent-platform/calls.jsonl` (or `AP_CALLS_LOG`; empty disables logging), opened `O_NOFOLLOW|O_NONBLOCK|O_APPEND|O_CREAT` mode `0600`, checked to be a regular file via `fstat`, and written with `write_all`. `word` is the first argument only when it is 2 to 16 bytes of `a-z` and `-` (starting with `a-z`) and only for a verb that has words of its own (`WORD_VERBS` in `crates/ap/src/calls.rs`: `review`, `deliver`, `intent`, `policy`, `hook`, `door`, `measure`, `merge`), else null. `options` are each argument before a lone `--` that is `--` followed by 2 to 24 bytes of `a-z` and `-` (starting with `a-z`), taking only the name of `--name=value` (in order, at most 16); arguments of any other form are dropped whole. `session` is the first of `AP_SESSION`, `CLAUDE_CODE_SESSION_ID`, `AGY_CONVERSATION_ID` matching `^[A-Za-z0-9._:-]+$` (<=128 B), else null. Calls inside a stage with `limits` are not in this file because the stage sees `/var/lib/agent-platform` read-only; whether `fn`, `hook` and a stage's `check` are used stands in `/var/lib/agent-platform/door.jsonl` (or `AP_DOOR_LOG`), under member `verb` (`specs/ap/door.md` R6).
- R2: No value, path, key, name, prompt or free text is logged (values of `--name=value`, everything from `--` on, and arguments outside the forms in R1 are not written; verbs outside `WORD_VERBS` always have `word: null`). Limit: because the log has no table of options, it cannot tell a value that itself has the form of an option (`--` followed by 2 to 24 bytes of `a-z` and `-`, starting with `a-z`). A write failure never delays past one stat, open, fstat and write (retrying only on `EINTR` or short writes inside `write_all`), never fails, prints nothing and never changes the exit code; tests on any host isolate logging with `AP_CALLS_LOG=""`.
- R3: When the regular file exceeds 8 MiB before append it is renamed to `<path>.1` (replacing it), with no lock and no age trim.
## Count
Calls inside a stage with `limits` are absent here; check `/var/lib/agent-platform/door.jsonl` (member `verb`) for `fn`, `hook` and a stage's `check`.
```python
import collections, json, subprocess
v, w, o = collections.Counter(), collections.Counter(), collections.Counter()
for p in ("/var/lib/agent-platform/calls.jsonl.1", "/var/lib/agent-platform/calls.jsonl"):
    try: f = open(p, errors="replace")
    except FileNotFoundError: continue
    with f:
        for s in f:
            try: r = json.loads(s)
            except ValueError: continue
            if not (isinstance(r, dict) and isinstance(r.get("verb"), str)): continue
            k = r["verb"]; v[k] += 1; w.update([(k, r["word"])] if isinstance(r.get("word"), str) else [])
            if isinstance(r.get("options"), list): o.update((k, x) for x in r["options"] if isinstance(x, str))
known = {l.split(":", 1)[0].strip() for l in subprocess.check_output(["ap", "--help"], text=True).splitlines() if l.startswith("  ") and ":" in l}
for k in sorted(v): print(k, v[k], {x: c for (vk, x), c in sorted(w.items()) if vk == k}, {f"--{x}": c for (vk, x), c in sorted(o.items()) if vk == k})
print("unused:", sorted(known - set(v)))
```
