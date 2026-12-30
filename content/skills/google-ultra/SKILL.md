---
name: google-ultra
description: "Use Google Ultra and cloud credits (coding CLIs, Drive, Colab GPUs, GCS offload) without shared-quota stalls or credential leaks."
---

# Google Ultra

Route workloads across Google Ultra subscription pools, GCP/GenAI cloud credits, Colab GPUs, Drive, and GCS without quota stalls or credential leaks.

## 1. Pool priority order

Check live rankings via `ont fn sql_route_model <<< '{"parameters":{"risk_tier":"high"}}'` and daily pool share via `ont fn sql_pool_daily_share <<< '{}'`:

1. **Rolling-window pools first**: route non-front-end building, extraction, long reading and the checking of facts to `agy`, Neon and Helium (Helium first for bulk work), before weekly caps or metered API credits; requests, intent, criteria, design, plan, judgement and what a person sees or handles stay with Opus 5.6 and wait when Opus has no quota left (models and accounts are those the policy file admits); read windows with `ap status --quota --text`.
2. **Monthly expiring GCP/GenAI credits**: spend earliest-expiring pools first across the six axes below.
3. **Colab GPU units**: use only when `ont render <<< '{"view":"credit_pools"}'` lists a Colab row.
4. **Cloud storage offload (GCS / Drive)**: move cold archives off VPS root to stay above the 10,240 MiB below which `./check` stops. Check archive ledger via `ont fn sql_archives_pending_prune <<< '{}'` and `ont search <<< '{"object_type":"offload_archive","limit":20}'`.
5. **Creative studio tools**: only when the user names the tool for the task; never for a screen, a page, a picture or a 3D asset of ours.

## 2. Six GCP credit axes

1. Multimodal PDF/OCR & media ingestion (`ap-batch-vertex transcribe` for YouTube audio + visual frames; do **not** run bulk calls with the unmanaged legacy `/usr/local/bin/ap-yt-transcribe`).
2. Batch evaluations.
3. GCS & Drive cold archival (`gcloud storage`, managed remote MCP if configured, or `rclone` with dedicated user-owned GCP OAuth `client_id`).
4. 24/7 PC-off VPS offload (overnight batch pipelines, indexing, verification).
5. Contextual Hybrid embeddings & search (`tools/find.py --hybrid`).
6. NotebookLM MCP when listed in active CLI MCP settings. No picture, page or 3D asset that a person sees: these are Opus 5.6's (skill `front-end`).

## 3. Batch runners (`ap-batch-vertex`, `ap-batch-claude`)

For async non-urgent workloads, run `describe` first (fallback: `/var/lib/agent-platform/deliver/lifecycle-platform/scripts/<name> describe`):

- **`ap-batch-vertex`** (ADC auth): bulk drift audits, finding triage, evals, corpus re-indexing, multimodal extraction, chunk-prefix synthesis. Generative batch jobs use `gemini-helium`; corpus embeddings keep the embedding model from `describe`.
- Academy work goes to batch with `--academy`, pupil data included, by the user's word of 2026-12-24 (`specs/ap/batch-runners.md` R15); send what the job needs. Without the flag, `submit` on both runners and `collect` on `ap-batch-claude` refuse Academy paths (`collect` on `ap-batch-vertex` takes no `--academy` and does not check the output path).
- **`ap-batch-claude`** (key file): `merge-review`, `mining`, `evals`, `drift` when Claude-family judging is required. Interactive Claude runs on `/root/.claude` (never interactive stage API keys; `anthropic-stage-key` stays on hold `act-rq-5803d722`).

## 4. Archival (`ap-archive`) & `rclone` stalls

- `/var/lib/agent-platform/deliver/lifecycle-platform/scripts/ap-archive` auto-sets `RCLONE_CONFIG` and tracks ledgers in `work.object_offload_archive` (`sql_archives_pending_prune`).
- **Upload-only safety boundary**: the classes marked `upload_only` in `ap-archive` (`UPLOAD_ONLY_CLASSES`) are **upload-only** (`ap-archive` refuses `prune` with `upload_only_class`). Any other deletion of local files of an `upload_only` class, by whatever way, requires a passed offline GPG `check-restore` verification and an explicit `owner_word` (`act_class=deletion`). For the other archive classes, `prune` requires a `restorable` record (set by `check-restore`) and a granted `owner_word` (`act_class=deletion`) for the exact target.
- Never rely on built-in shared `rclone` OAuth clients (`403`/`429` stalls): use managed remote MCP where configured, `gcloud storage` for bulk GCS, or a dedicated user-owned GCP OAuth `client_id` for scheduled Drive sync.

## 5. Safety boundaries

- Never print, log, commit, or write to store records any OAuth tokens, client secrets, service-account keys, `rclone` configs, or ADC files.
- Never modify, move, or delete external shared Drive/GCS folders without explicit user instruction in the current task.
- Verify remote object presence, checksum/size, and required recovery copy before deleting local files after offload; for classes marked `upload_only` in `ap-archive`, `prune` is refused and any other deletion still requires section 4's passed `check-restore` and explicit `owner_word` (`act_class=deletion`), and for the other classes section 4's `check-restore` and `owner_word` requirements apply.
