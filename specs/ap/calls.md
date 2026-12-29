# The call log of `ap`

Purpose: record which known verbs, sub-words and option names are called, so unused ones can be deleted.
## Requirements
- R1: Each call of `ap` with a known verb appends one line `{"at","verb","word","options","session"}` to `/var/lib/agent-platform/calls.jsonl` (or `AP_CALLS_LOG`; empty disables logging), opened `O_NOFOLLOW|O_NONBLOCK|O_APPEND|O_CREAT` mode `0600` with one write. `word` is the second arg matching `^[a-z-]+$` (<=64 B, not starting with `-`), else null; `options` are args before `--` matching `^--[a-z-]+$` (name only, <=64 B, in order, at most 16); `session` is the first of `AP_SESSION`, `CLAUDE_CODE_SESSION_ID`, `AGY_CONVERSATION_ID` matching `^[A-Za-z0-9._:-]+$` (<=128 B), else null.
- R2: No value, path, key, prompt or free text is logged (`--x=value` is ignored). A write failure never delays past one stat, open and write, never fails, prints nothing and never changes the exit code; on checking machines `/var/lib/agent-platform` does not exist so nothing is written.
- R3: When the regular file exceeds 8 MiB before append it is renamed to `<path>.1` (replacing it), with no lock and no age trim.
## Count
`python3 -c 'import collections,json,sys; v,o=collections.Counter(),collections.Counter(); [(v.update([r["verb"]]),o.update((r["verb"],x) for x in r["options"])) for l in open(sys.argv[1]) if (r:=json.loads(l))]; print("\n".join(f"{k}\t{v[k]}\t"+", ".join(f"--{x}:{c}" for (vk,x),c in sorted(o.items()) if vk==k) for k in sorted(v)))' /var/lib/agent-platform/calls.jsonl`
