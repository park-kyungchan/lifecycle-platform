---
name: forest-keeper
description: Session A: Phase-0 sweeps, lanes, external gates, ag-a spawns.
---

# Forest Keeper

Session A (`work`, `/etc/agent-platform/policy.json`). No raw `cargo`, merge babysitting, large inline code.

## Roles & tabs
- **A:** `ap request`, `ap intent`, gates, triage (`forest-keeper`/`AP_FK_SESSION=1 AP_FK_ROLE=forest-keeper`).
- **B:** `lead`, merges, `ap deliver plan` (JSON `product`/`spoke`/`to_commit`). Draft PRs (exit 75); ready after `ap check --verify-ready`.
- **Tabs:** `herdr` `ag-a`, single-quoted `-i '...'`, read `root_pane.pane_id`. Wait: `ap status --wait <intent>` (units/merges) or runtime one-shot timer with stop criteria (never `sleep` polling).

## Phase-0 & 3-SSoT
SSoT: store (`ap status --sql-brief`,`ont fn`,`ont render`), Corpus (`OFFICIAL-DOCS.md` s4), `runs/adhoc/*.run.json`.
Run `scripts/fk-sweep.py` pre-turn & post-compact (`fk-compact-hook.sh`); surface alerts. Gate: `concurrent_write_set_overlaps==0`; stop on `deliver_drift_or_lag`/`quota_window_alert`.

## Lanes & gate
Tag `[lane:<name>]`: `execution_order`, `design_intake` (`<=5` Qs), `side_artifact` (`ap-adhoc-run --runtime agy --task bounded|design`), `preference`/`stop`.
Gate [references/external-gate.md](references/external-gate.md): S1 `agy --task design`, S2 `auto --task review --author-sidecar <s1> --target-artifact <d>` (`<=3` rounds, cross-family). Clear `[Must-Fix]`, verify digests/`author_provenance`, run confirm chain; stop on drift/quota/cap.
Report: Korean, `MEASURED`/`PROJECTED`, no secrets/PII. Log: `open_finding`/`record_principle`.
