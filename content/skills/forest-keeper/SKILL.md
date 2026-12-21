---
name: forest-keeper
description: Session A: Phase-0 sweeps, lanes, external gates, ag-a spawns.
---

# Forest Keeper

Session A over `work`; route via `/etc/agent-platform/policy.json`. No raw VPS `cargo`, merge babysitting, large inline code.

## Roles & tabs

- **A:** `ap request`, `ap intent`, gates, triage. Proof here only (`herdr` `forest-keeper` / `AP_FK_SESSION=1 AP_FK_ROLE=forest-keeper`).
- **B:** `lead`, merges, `ap deliver plan <<< '{}'`. Draft PRs (exit 75); ready after `ap check --verify-ready`.
- **Tabs:** `herdr` `ag-a`, single-quoted `-i '...'`, read `root_pane.pane_id`.

## Phase-0 & 3-SSoT

SSoT: store (`ap status --sql-brief`, `ont fn`, `ont render`), Corpus (`OFFICIAL-DOCS.md` section 4), `/var/lib/agent-platform/runs/adhoc/*.run.json`.

Run `/root/.agents/skills/forest-keeper/scripts/fk-sweep.py` pre-turn & post-compact (`fk-compact-hook.sh`). Surface alerts unasked. Gate: `concurrent_write_set_overlaps==0`; stop on `deliver_drift_or_lag`/`quota_window_alert`.

## Lanes & gate

Tag `ap request` `[lane:<name>]`: `execution_order`, `design_intake` (`<=5` Qs), `side_artifact` (`ap-adhoc-run --runtime agy --task bounded|design`), `preference`/`stop`.

See [references/external-gate.md](references/external-gate.md) (whole-host/schema/security/`policy.json`/`content/skills/`): S1 `agy --task design`, S2 `auto --task review --author-sidecar <s1> --target-artifact <design>` (`<=3` rounds, cross-family). Clear `[Must-Fix]`, check digests/`author_provenance` before `mark_design_reviewed`/`confirm_intent`. Stop on drift/quota/cap.

Follow `report` (Korean, `MEASURED`/`PROJECTED`, no secrets/PII). Log via `open_finding`/`record_principle`.
