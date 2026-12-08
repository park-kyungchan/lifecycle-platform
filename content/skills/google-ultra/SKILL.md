---
name: google-ultra
description: Maximize Google Ultra subscription and cloud credits across coding CLIs, Drive MCP, Colab GPUs, and GCS offload while avoiding shared-quota stalls and protecting credentials.
---

# Google Ultra

Use when routing workloads across Google Ultra subscription pools, GCP/GenAI cloud credits, Colab GPUs, Google Drive, or Google Cloud Storage (`gcs`). Applies across all coding CLIs on the host.

## 1. Value priority order

Consume renewable and expiring pools in this order before spending durable budget or scarce VPS disk:

1. **Rolling 5-hour refresh pools first**: send interactive coding, review, and reasoning bursts to Antigravity (`agy`) rolling 5-hour subscription pools before touching weekly caps or metered API credits.
2. **Monthly expiring GCP / GenAI cloud credits**: offload 24/7 VPS background workloads, batch inference, and scheduled pipelines while the local PC is off so monthly credits do not expire unused.
3. **Colab GPU units**: run GPU-bound training, embedding, or heavy evaluation jobs on Colab GPU runtimes instead of CPU-bound VPS execution.
4. **Large cloud storage offload**: move cold archives, dataset snapshots, and build/backup artifacts off the VPS root filesystem to GCS or Drive to stay safely above the 10,240 MiB disk floor (`BUILD-AND-DELIVERY.md` section 2).
5. **Creative studio tools**: reserve media/creative studio quotas for user-directed multimedia tasks.

## 2. Avoiding `rclone` shared-quota stalls

Built-in shared `rclone` OAuth clients hit global Google Drive rate limits (`403`/`429` quota stalls). Match the tool to the workload:

- **Interactive CLI-agnostic Drive access**: use the Google Official Managed Remote MCP (`https://drivemcp.googleapis.com/mcp/v1`) configured in the active CLI's MCP settings (`CLI-RUNTIMES.md` sections 1 and 5).
- **Bulk GCS archival and offload**: use `gcloud storage` (`cp`, `rsync`, `ls`) directly against GCS buckets for cold artifacts, snapshots, and large transfers.
- **Batch `rclone` Drive sync**: when `rclone` is required for scheduled or batch Drive sync, configure a dedicated user-owned GCP OAuth `client_id` in the local `rclone` config—never rely on the shared default client.

## 3. Safety boundaries

- **Never print, log, or commit credentials**: keep OAuth tokens, client secrets, service-account keys, `rclone` configs, and ADC credential files out of stdout, logs, commits, and store records (`AGENTS.md` section 5).
- **Protect external shared folders**: never modify, move, or delete external shared Google Drive or GCS folders without explicit user instruction in the current task.
- **Verify before deleting**: confirm remote object presence and checksum/size plus any required recovery copy before deleting local VPS files after offload.
