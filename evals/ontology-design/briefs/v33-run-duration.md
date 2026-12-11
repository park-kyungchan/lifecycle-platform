---
id: v33-run-duration
versions: [32, 33]
construct: property
---
## Situation

The Lead wants to measure waste: the minutes that stage runs spend before they end in a timeout, a cut or a kill, over a time window.

A `run` object has `state`, `started_at` and `ended_at`, the times as UTC texts; it has no duration. Stages started without a unit or an intent are recorded by an hourly pass that reads the stage record files; it records them with the state `session` and drops the stage's own end state (timeout, cut, killed, ok). Today a script in one task directory computes timeout minutes from that directory's own run files and never reads the store.

The command that closes a run knows the whole seconds from the run's start to its end. The hourly pass knows each stage record's end state and its seconds.

## Constraints

- A native SQL function of the store reads views only. It cannot turn a UTC text into a number: `strftime`, `unixepoch` and `julianday` are denied, and the minute helpers take integers.
- Runs closed before the change carry no duration, and they cannot be rewritten.
- About 3,500 runs exist; a few new runs close every hour.

## Question

How does the store come to answer "minutes lost by end state over a window"? Name what the schema adds, who writes it and when, and how runs from before the change are treated. Say which designs you rejected and why, citing the corpus as path:a-b.
