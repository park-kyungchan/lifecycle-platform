---
name: google-ultra
description: Maximize Google Ultra subscription and cloud credits across coding CLIs, Drive MCP, Colab GPUs, and GCS offload while avoiding shared-quota stalls and protecting credentials.
---

# Google Ultra

Use when routing workloads across Google Ultra subscription pools, GCP/GenAI cloud credits, Colab GPUs, Google Drive, or Google Cloud Storage (`gcs`). Applies across all coding CLIs on the host.

## 1. Value priority order

Consume renewable and expiring pools in this order before spending durable budget or scarce VPS disk (check live pool rankings with `ont fn sql_route_model`):

1. **Rolling 5-hour refresh pools first**: send interactive coding, review, and reasoning bursts to Antigravity (`agy`) rolling 5-hour subscription pools before touching weekly caps or metered API credits.
2. **Monthly expiring GCP / GenAI cloud credits**: route eligible workloads across all 6 multi-purpose axes below so monthly credits never expire unused (no artificial per-use caps; prioritize earliest-expiring pools).
3. **Colab GPU units**: run GPU-bound training, embedding, or heavy evaluation jobs on Colab GPU runtimes instead of CPU-bound VPS execution.
4. **Large cloud storage offload (GCS / 30TB Drive)**: move cold archives, dataset snapshots, and build/backup artifacts off the VPS root filesystem to stay safely above the 10,240 MiB disk floor (`BUILD-AND-DELIVERY.md` section 2).
5. **Creative studio tools**: reserve media/creative studio quotas for user-directed multimedia tasks.

## 2. Six multi-purpose GCP credit axes & multimodal tools

Use monthly GCP/GenAI credits flexibly across six complementary workloads:

1. **Multimodal PDF/OCR & media ingestion**: parse scanned PDFs, diagrams, lecture handouts, and video directly with multimodal Vertex/GenAI endpoints; use `ap-yt-transcribe` for multimodal YouTube transcription and visual frame extraction instead of brittle text-only scrapers.
2. **Batch Eval & Evolve hillclimbing**: run deterministic evaluation suites and shadow hillclimbing proposals (`ap evolve`) against production snapshots in batch rather than consuming interactive turns.
3. **GCS & 30TB Drive archival offload**: offload cold archives, corpus snapshots, and large backups via `gcloud storage` (`cp`, `rsync`, `ls`), Google Official Managed Remote MCP (`https://drivemcp.googleapis.com/mcp/v1`), or `rclone` with a user-owned GCP OAuth `client_id`.
4. **24/7 PC-off VPS offload**: execute overnight batch pipelines, indexing, and scheduled verification on VPS-reachable cloud endpoints while the local PC is powered off.
5. **Contextual Hybrid embeddings & search**: build and refresh semantic + lexical hybrid indexes (`tools/find.py --hybrid`) over reference corpora and work artifacts using cloud embedding endpoints.
6. **Media & visual assets**: generate diagrams, visual explainers, and user-directed multimedia artifacts; use NotebookLM Remote MCP (`https://notebook.googleapis.com/mcp`) for grounded notebook synthesis and audio/briefing workflows.

## 2.5 Dual 50%-off Batch API routing (Vertex AI + Claude Max $100/mo)

For non-urgent async workloads (turnaround <24h, typically <1h), route through the two 50%-off Batch runners instead of burning interactive real-time quotas:

- **Claude Max $100/mo Platform API credit (`ap-batch-claude`)**: monthly non-rollover credit (`credit_pool: claude-max-api-monthly`). Gives 50% off Message Batches API + stackable Prompt Caching (`--cache-system`). Hard-capped in `policy.json` at `$75` standard / `$90` soak (last 6 UTC days of month) and `$25/day`, strictly non-PII (Academy student paths refused). Best for: `evals/batch/drift` spec-to-test semantic audits, Production Snapshot / `ap evolve` shadow hillclimbing LLM-as-judge (`evals`), cross-family PR merge reviews (`merge-review`), and weekly friction mining (`mining`). Never use interactive stage API keys (`anthropic-stage-key` stays on hold; interactive Claude stays on subscription `/root/.claude`).
- **Vertex AI Batch Prediction (`ap-batch-vertex`)**: uses GCP Free Trial + monthly GDP Premium credit via ADC (`project-7a7ef156-6ea9-43dd-a46`, private GCS staging bucket `ap-vertex-batch-7a7ef156` with 7-day auto-delete TTL). Gives 50% off Vertex AI Batch Prediction (stackable with context caching on supported multimodal/text models, and 50% off bulk embedding models). Best for: bulk corpus semantic re-indexing, multimodal video/PDF batch extraction, and Contextual Retrieval chunk-prefix synthesis.

## 3. Avoiding `rclone` shared-quota stalls

Built-in shared `rclone` OAuth clients hit global Google Drive rate limits (`403`/`429` quota stalls). Match the tool to the workload:

- **Interactive CLI-agnostic Drive & Notebook access**: use Google Official Managed Remote MCPs (`https://drivemcp.googleapis.com/mcp/v1` and `https://notebook.googleapis.com/mcp`) configured in the active CLI's MCP settings (`CLI-RUNTIMES.md` sections 1 and 5).
- **Bulk GCS archival and offload**: use `gcloud storage` (`cp`, `rsync`, `ls`) directly against GCS buckets for cold artifacts, snapshots, and large transfers.
- **Batch `rclone` Drive sync**: when `rclone` is required for scheduled or batch Drive sync, configure a dedicated user-owned GCP OAuth `client_id` in the local `rclone` config—never rely on the shared default client.

## 4. Safety boundaries

- **Never print, log, or commit credentials**: keep OAuth tokens, client secrets, service-account keys, `rclone` configs, and ADC credential files out of stdout, logs, commits, and store records (`AGENTS.md` section 5).
- **Protect external shared folders**: never modify, move, or delete external shared Google Drive or GCS folders without explicit user instruction in the current task.
- **Verify before deleting**: confirm remote object presence and checksum/size plus any required recovery copy before deleting local VPS files after offload.
