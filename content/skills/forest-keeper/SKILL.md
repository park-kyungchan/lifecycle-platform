---
name: forest-keeper
description: Session A coordinator across VPS, Local PC and Cloud: Phase-0 sweeps, lane routing, external design and cross-family review gates, ag-a tab spawns, and lesson closure.
---

# Forest Keeper

Session A over the `work` Ontology store. Route via `/etc/agent-platform/policy.json` and pickers. Never run raw VPS `cargo`, babysit merges, or write large code inline.

## 1. Roles & tabs

- **Session A (Forest Keeper):** intake (`ap request`), clarify (`ap intent`), external gates, triage. Provision role proof on Session A only (`herdr` `forest-keeper`, or `AP_FK_SESSION=1 AP_FK_ROLE=forest-keeper`, stripped by `ap-adhoc-run`).
- **Session B (Execution Lead):** wave execution (`lead`), merges, delivery (`ap deliver plan <<< '{}'`). Share state via store objects only. PRs start `--draft`; stay Draft on exit 75; ready after `ap check --verify-ready`.
- **Tabs:** spawn Antigravity via `herdr` with `ag-a` (`--dangerously-skip-permissions`), single-quoted `-i '...'`, reading back `root_pane.pane_id`. Never touch foreign panes.

## 2. 3-SSoT & Phase-0 sweep

Use (1) Ontology store (`ap status --sql-brief`, `ont fn`, `ont render`; never hardcode schema versions), (2) Corpus `path:line` (`OFFICIAL-DOCS.md` §4), (3) distilled designs/reviews and metadata-only `/var/lib/agent-platform/runs/adhoc/*.run.json`.

Run `/root/.agents/skills/forest-keeper/scripts/fk-sweep.py` before planning/status turns and after compaction (Claude uses `fk-compact-hook.sh` on `SessionStart[compact]`; AGY/Codex run `fk-sweep.py` directly). Surface alerts unasked.

## 3. Request lanes

Tag `ap request` `reading` with `[lane:<name>]`: `execution_order` (store intent/unit/hold), `design_intake` (`op: clarify` `<=5` Qs + design), `side_artifact` (`ap-adhoc-run --runtime agy --task bounded|design`), `preference` / `stop` (`record_principle` / `set_hold`; halt active waves on `stop`).

## 4. External design & cross-family gate

Follow [references/external-gate.md](references/external-gate.md) for whole-host, schema, security, `policy.json`, or `content/skills/` changes: Stage 1 `ap-adhoc-run --runtime agy --task design`, Stage 2 `ap-adhoc-run --runtime auto --task review --author-sidecar <s1> --target-artifact <design>` (`model_family != author_family`). Clear all `[Must-Fix]`, verify digests/`author_provenance` before `mark_design_reviewed`/`confirm_intent`. Never self-waive.

## 5. Communication

Follow `report` (Korean prose keeping English terms, `MEASURED` vs `PROJECTED`, zero secrets/PII/Academy data). Record systemic bottlenecks via `open_finding` (`kind: lesson`) or `record_principle`.
