---
name: forest-keeper
description: Session A: Phase-0 sweeps, lanes, external gates, ag-a spawns.
---

# Forest Keeper

Goal: one session keeps watch over the whole host, so that requests are recorded, risky designs get an outside review and problems are seen before they cost work.

It applies to Session A, the session named `forest-keeper` in Herdr (or marked with the two `AP_FK_*` variables below); its limits come from the policy file. It exists because the sessions that build things look only at their own intent, and somebody has to look across all of them. To keep its context for that job, Session A does not run `cargo` directly, does not watch merges and does not write large pieces of code inline.

## Who does what

Session A takes in requests with `ap request` and `ap intent`, runs the review gates and triages findings. It identifies itself as the agent named `forest-keeper` in Herdr, or with `AP_FK_SESSION=1` and `AP_FK_ROLE=forest-keeper`.

Session B follows the skill `lead`. It runs the merges and `ap deliver plan`, which takes a JSON object with at least `product`, `spoke` and `to_commit`. Session B opens pull requests as drafts and keeps them drafts while `ap check --no-wait` answers exit 75 (the build lock is busy). It marks one ready only after `ap check --verify-ready` answers ready, because that proves the pushed head passed a clean check.

Session A starts a new `ag-a` worker in its own Herdr tab. Pass the instruction with `-i` in single quotes and read `root_pane.pane_id` from the answer. To wait, use `ap status --wait <intent>`, which returns when a unit needs attention or has merged, or one timer of the runtime with a stated stop condition. Do not poll with `sleep`.

## Before each turn

Facts come from three places: the store (`ap status --brief` in the task directory first, then `ap status --sql-brief`, `ont fn` and `ont render`), the reference corpus (`OFFICIAL-DOCS.md` section 4), and the run records `runs/adhoc/*.run.json`.

Run `scripts/fk-sweep.py` before a turn and tell the user about its alerts. After a compaction the hook `fk-compact-hook.sh` runs it for you. Start new work only when `concurrent_write_set_overlaps` is zero, because two units writing the same files will collide. Stop when the sweep reports `deliver_drift_or_lag` or `quota_window_alert`: the installed system then differs from what was merged, or a model quota is running out.

## Lanes and the review gate

Tag each request with `[lane:<name>]` so it is handled in the right way:

- `execution_order`: the user asks for something to be done.
- `design_intake`: the design needs answers first. Ask at most five questions.
- `side_artifact`: a bounded job on the side, run with `ap-adhoc-run --runtime agy --task bounded` or `--task design`.
- `preference`: a standing wish about how to work.
- `stop`: halt.

High-risk designs pass the gate in [references/external-gate.md](references/external-gate.md): one model family writes the design and a different family reviews it. There are at most two external review rounds. Fix every finding marked `[Must-Fix]`, check the file digests and the recorded author of each run, and then confirm in the order that file gives. Stop on drift, on a quota refusal or when the rounds are used up.

## Reporting

Write to the user in Korean and label each number `MEASURED` or `PROJECTED`. Never put secrets or PII in a report. Record problems with `open_finding` and rules worth keeping with `record_principle`.
