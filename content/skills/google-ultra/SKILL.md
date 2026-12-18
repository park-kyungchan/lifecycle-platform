---
name: google-ultra
description: Use Google Ultra and cloud credits (coding CLIs, Drive, Colab GPUs, GCS offload) without shared-quota stalls or credential leaks.
---

# Google Ultra

Use when routing workloads across Google Ultra subscription pools, GCP/GenAI cloud credits, Colab GPUs, Google Drive, or Google Cloud Storage (`gcs`). Applies across all coding CLIs on the host.

## 1. Value priority order

Consume renewable and expiring pools in this order before spending durable budget or scarce VPS disk (check live pool rankings with `ont fn sql_route_model`):

1. **Rolling-window pools first**: send interactive coding, review, and reasoning bursts to Antigravity (`agy`) subscription pools before touching weekly caps or metered API credits; read the windows with `ap status --quota`.
2. **Monthly expiring GCP / GenAI cloud credits**: route eligible workloads across all 6 multi-purpose axes below so monthly credits never expire unused; prioritize earliest-expiring pools.
3. **Colab GPU units**: read units from the pool's row in the view; when the view has no Colab row, Colab is not a route. Otherwise run GPU-bound training, embedding, or heavy evaluation there instead of on the CPU-bound VPS.
4. **Large cloud storage offload (GCS / Drive)**: move cold archives, dataset snapshots, task-dir archives (`ap-archive plan task-dirs`, indexed in `archive/INDEX.md`), and build/backup artifacts off the VPS root filesystem to stay safely above the 10,240 MiB disk floor (`BUILD-AND-DELIVERY.md` section 2). Drive's size and every pool's remainder are read from the view: `printf '{"view":"credit_pools"}\n' | ont render`.
5. **Creative studio tools**: reserve media/creative studio quotas for user-directed multimedia tasks.

## 2. Six multi-purpose GCP credit axes & multimodal tools

Use monthly GCP/GenAI credits flexibly across six complementary workloads:

1. **Multimodal PDF/OCR & media ingestion**: parse scanned PDFs, diagrams, lecture handouts, and video directly with multimodal Vertex/GenAI endpoints; use `ap-yt-transcribe` for multimodal YouTube transcription and visual frame extraction instead of brittle text-only scrapers.
2. **Batch Eval & Evolve hillclimbing**: run deterministic evaluation suites and shadow hillclimbing proposals (`ap evolve`) against production snapshots in batch rather than consuming interactive turns.
3. **GCS & Drive archival offload**: offload cold archives, corpus snapshots, and large backups via `gcloud storage` (`cp`, `rsync`, `ls`), a managed remote MCP server when the active CLI's own MCP settings list it, or `rclone` with a user-owned GCP OAuth `client_id`. Drive's size: the view `credit_pools`.
4. **24/7 PC-off VPS offload**: execute overnight batch pipelines, indexing, and scheduled verification on VPS-reachable cloud endpoints while the local PC is powered off.
5. **Contextual Hybrid embeddings & search**: build and refresh semantic + lexical hybrid indexes (`tools/find.py --hybrid`) over reference corpora and work artifacts using cloud embedding endpoints.
6. **Media & visual assets**: generate diagrams, visual explainers, and user-directed multimedia artifacts; use a NotebookLM MCP server for grounded notebook synthesis and audio/briefing workflows when the active CLI's own MCP settings list it (verify there).

## 2.5 Batch routing (Vertex AI + Claude)

For non-urgent async workloads (turnaround <24h, typically <1h), route through the two batch runners instead of burning interactive real-time quotas. What a runner accepts (models, default locations, caps) is what its `describe` prints; call it by name; only when the name's `describe` exits non-zero, call `/var/lib/agent-platform/deliver/lifecycle-platform/scripts/<name> describe`, the delivery clone's copy:

- **Vertex AI (`ap-batch-vertex`)**: `ap-batch-vertex describe`. Auth is ADC. Primary 50%-off batch pool for non-PII workloads: bulk doc/spec drift audits, finding triage, evals, corpus semantic re-indexing, multimodal video/PDF batch extraction, and Contextual Retrieval chunk-prefix synthesis. Generative batch jobs use **only `neon`** (complex bulk tasks) **and `helium`** (simpler/standard bulk tasks) — never older preview flash or carbon batch models; corpus embeddings keep the embedding model (`ap-batch-vertex describe`).
- **Claude (`ap-batch-claude`)**: `ap-batch-claude describe`. Non-PII only (Academy student paths refused). Available for `merge-review`, `mining`, `evals`, and `drift` when Claude-family judging is required; interactive Claude stays review-only on subscription `/root/.claude` (never interactive stage API keys; `anthropic-stage-key` stays on hold `act-rq-5803d722`).

## 3. Avoiding `rclone` shared-quota stalls

Built-in shared `rclone` OAuth clients hit global Google Drive rate limits (`403`/`429` quota stalls). Match the tool to the workload:

- **Interactive CLI-agnostic Drive & Notebook access**: use a managed remote MCP server only when the active CLI's own MCP settings list it; verify there (`CLI-RUNTIMES.md` sections 1 and 5).
- **Bulk GCS archival and offload**: use `gcloud storage` (`cp`, `rsync`, `ls`) directly against GCS buckets for cold artifacts, snapshots, and large transfers.
- **Batch `rclone` Drive sync**: when `rclone` is required for scheduled or batch Drive sync, configure a dedicated user-owned GCP OAuth `client_id` in the local `rclone` config—never rely on the shared default client.

## 4. Safety boundaries

- **Never print, log, or commit credentials**: keep OAuth tokens, client secrets, service-account keys, `rclone` configs, and ADC credential files out of stdout, logs, commits, and store records (`AGENTS.md` section 5).
- **Protect external shared folders**: never modify, move, or delete external shared Google Drive or GCS folders without explicit user instruction in the current task.
- **Verify before deleting**: confirm remote object presence and checksum/size plus any required recovery copy before deleting local VPS files after offload.
