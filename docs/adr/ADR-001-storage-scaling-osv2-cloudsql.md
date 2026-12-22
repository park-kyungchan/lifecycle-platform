# ADR-001: Storage Scaling — Palantir OSv2-Aligned Stages 1–3 and Cloud SQL Target

- **Status:** Accepted
- **Date:** 2026-12-08
- **Amended:** The work store moved to PostgreSQL, and `scripts/ap-store-archive` with its timer was removed. Section 5 says what it did; its segments stay, and the monthly restore drill reads one back (`deploy/README.md`, "The store's archive").
- **Scope:** `lifecycle-platform` ontology store (`ont-sql`, `ont serve`), vector corpus (`corpus-vectors.sqlite`), cold archive tooling (`scripts/ap-store-archive`), and trigger telemetry (`scripts/ap-storage-check`)
- **Primary SSoT References:**
  - Palantir Foundry Object Backend Overview (`/root/workspace/external/reference-docs/palantir/docs/foundry/object-backend/overview.md:17-33,68-71,94-114`)
  - Palantir OSv1 to OSv2 Breaking Changes (`/root/workspace/external/reference-docs/palantir/docs/foundry/object-backend/object-storage-v2-breaking-changes.md:11-38`)
  - Palantir Object Set Service (OSS) Limitations (`/root/workspace/external/reference-docs/palantir/docs/foundry/ontologies/oss-limitations.md:76-78`)
  - Palantir Ontology Semantic Search Overview (`/root/workspace/external/reference-docs/palantir/docs/foundry/ontology/overview-semantic-search.md:13-17`)

## 1. Context

`ont-sql` (`engine/specs/ont/store-sql.md`) stores each ontology domain as a single SQLite file in WAL mode (`heads`, `history`, `action_log`, `action_edits`, `fn_calls`, `schema_installs`, plus `object_<type>` and `link_<link>` views). Semantic search embeddings live alongside in `/var/lib/agent-platform/corpus-vectors.sqlite`.

As operational volume grows, three bottlenecks emerge in a pure SQLite deployment:

1. **Read scan latency on `heads`:** `object_<type>` views project properties via `json_extract(fields, '$.<prop>.value')` over `heads` (`PRIMARY KEY(type, key) WITHOUT ROWID`). Without secondary expression indexes, filtered queries (`WHERE status = ...`, `WHERE unit = ...`, `WHERE created_at >= ...`) scan every row of the object type.
2. **Concurrent write contention (`store_busy`):** SQLite permits one writer at a time per file. Under concurrent HTTP callers hitting `ont serve`, unsynchronized `BEGIN IMMEDIATE` transactions collide and risk `SQLITE_BUSY` (`store_busy`, never retried by `ont-sql` R4).
3. **Unbounded append-only growth & multi-host scaling ceiling:** `history` and `action_log` grow monotonically; vector search over large chunk tables and multi-host active writes eventually exceed single-node SQLite capacity.

## 2. Architectural Alignment with Palantir Object Storage v2 (OSv2)

Palantir's Object Storage v2 architecture (`overview.md:17-33,68-71,94-114`) separates dimensions of concern that legacy Phonograph (OSv1) conflated:

| Palantir OSv2 Component | Responsibility (SSoT) | `lifecycle-platform` Mapping |
| :--- | :--- | :--- |
| **Ontology Metadata Service (OMS)** | Schema definitions of object types, link types, action types, functions (`overview.md:27,34-38`). | `ontology/*.schema.json`, `schema_installs`, `ont schema plan/install`. |
| **Object Data Funnel** | Single orchestrated write path ingesting datasources and Action edits into object databases (`overview.md:31,68-71,100`). | **Stage 2:** `ont serve` in-process single-writer serialization queue around mutating HTTP/MCP routes (`action/apply`, future `action/batch`/`schema/install`) while WAL reads execute concurrently. |
| **Actions & Action Log** | Only sanctioned mutation path; no direct low-level DB edits (`object-storage-v2-breaking-changes.md:22-33`). | All mutations flow through `ont action apply` / `ont serve /v1/action/apply`; agents and `ap` never mutate SQLite files directly. |
| **Object Set Service (OSS) & Indexing** | Fast filtered reads, aggregations, hybrid execution boundaries (`overview.md:29,46-50`, `oss-limitations.md:76-78`: 100k in-memory boundary before distributed compute). | **Stage 1:** Automatic SQLite partial expression indexes (`idx_ont_<type>_<prop>`) on `heads` created on schema install; **Stage 3:** Cloud SQL PostgreSQL B-tree/GIN/HNSW indexes. |
| **Materializations (Writeback)** | Optional historical materialization & retention decoupled from live object reads (`object-storage-v2-breaking-changes.md:25,27-33`). | **Stage 1:** Cold Archive Materialization (`scripts/ap-store-archive`, daily timer: `fn_calls` after 7 days, `history` & `action_log` after 30) exporting to `.jsonl.gz` + `.sha256` + an encrypted off-host copy before a verified prune; `VACUUM` optional (`--vacuum`). |
| **Semantic Search (Embeddings)** | Vector embeddings associated with Ontology objects for nearest-neighbor retrieval (`overview-semantic-search.md:13-17`). | SQLite `corpus-vectors.sqlite` in Stages 1–2; **Stage 3:** `pgvector` (or AlloyDB for PostgreSQL if >10M vectors) co-located with object storage. |

## 3. Decision: Three-Stage Storage Scaling Plan

### Stage 1 (Immediate — Zero Infrastructure Migration)

1. **Automatic Partial Expression Indexes on `heads` (`engine/crates/ont-sql/src/install.rs`):**
   - During `replace_views` (invoked by `install_in` and `carry`), drop stale `idx_ont_%` indexes and automatically create partial expression indexes on `heads` for filterable scalar properties of each object type:
     - Value types with `enum` constraints or `utc_time` (and scalar `boolean`, `timestamp`, `date`),
     - Reference properties (`ref`),
     - Scalar/value-type properties named `status`, `state`, `detector`, `role`, `kind`, `provider`, or `suite`.
   - DDL form (exploiting `heads` `PRIMARY KEY(type, key) WITHOUT ROWID` so SQLite appends `(type, key)` and immediately uses the index without waiting for `ANALYZE`, while eliminating cross-type write amplification):
     ```sql
     CREATE INDEX IF NOT EXISTS "idx_ont_<type>_<prop>"
       ON heads(json_extract(fields, '$.<prop>.value'))
       WHERE type='<type>' AND retracted=0;
     ```
2. **Cold Archive Materialization (`scripts/ap-store-archive`, section 5):**
   - Exports `fn_calls` rows older than 7 days (keeping the rows whose text a kept deduplicated row needs), `history` rows older than 30 days (strictly excluding any `history.sequence` referenced by `heads.sequence` so live heads and foreign keys remain intact), `action_log` rows older than 30 days, and linked `action_edits` rows to gzipped JSONL (`.jsonl.gz`) plus a `.sha256` manifest and JSON summary.
   - Default mode is **read-only export** (dry-run/no-prune).
   - Optional `--upload-gcs <bucket>` offloads verified archives to GCS (or 30TB Drive workflow via `ap-drive`).
   - Pruning deletes archived rows, in transactions of at most 500 rows, **only** when `--prune --confirm` are both passed **and** on-disk `.jsonl.gz` decompression + SHA-256 checksum verification succeed; `PRAGMA foreign_key_check` is read after it, and `PRAGMA wal_checkpoint(TRUNCATE); VACUUM;` run only with `--vacuum`. **`heads` is never modified or pruned.**
3. **Stage 3 Trigger Telemetry (`scripts/ap-storage-check`):**
   - Inspects domain SQLite files (`/var/lib/ontology-platform/ont/v2/*.sqlite`), `ont --sql-store <store> describe` payload size (`describe_bytes`), and vector corpus (`/var/lib/agent-platform/corpus-vectors.sqlite`) read-only, reporting sizes, `heads`/`history`/`action_log` row counts, `idx_ont_*` counts, vector chunk counts, `describe_bytes`, and Stage 3 trigger status (`status: "ok" | "warn"`, `stage3_triggers: [...]`, `measurement_failed: [...]`), with optional `--record <path>` JSONL time-series append. A failed `describe_bytes` measurement (`ont` exits non-zero, times out, or cannot run) sets `status: "warn"` with `measurement_failed` naming `describe_bytes` and its `cause` (not a Stage 3 trigger). `ap-storage-check.service` passes `--fail-on-measurement-failure`, which exits 1 only when `measurement_failed` is non-empty so `ap watch`'s `services` detector reports `failed ap-storage-check.service`, while a Stage 3 trigger stays `status: "warn"` in stdout and the `--record` line and exits 0 under the unit (`--fail-on-warn` stays available for manual use). Reason: a met Stage 3 trigger opens a finding: `ap watch`'s `storage` detector reads the newest `--record` line and opens one finding per met trigger (`stage3 <metric> <target>`, severity `act`), sees it again while it stays met and closes it once a newer line no longer holds it (`specs/ap/watch.md` R52), while a broken measurement keeps a watch finding of its own (`failed ap-storage-check.service`), which a dismissed or long-standing capacity finding can never hide (`/root/workspace/external/reference-docs/palantir/docs/foundry/health-checks/checks-reference.md:52-53`, `/root/workspace/external/reference-docs/palantir/docs/foundry/health-checks/watching-checks.md:41`).

### Stage 2 (Immediate — Palantir Object Data Funnel in `ont serve`)

- Add an in-process single-writer serialization gate (`Arc<Mutex<()>>`) in `engine/crates/ont/src/serve.rs` guarding mutating HTTP/MCP routes (`/v1/action/apply`, MCP `ont_action_apply`, and any future mutating routes such as `action/batch` or `schema/install`).
- Read routes (`/healthz`, `/v1/describe`, `/v1/get`, `/v1/search`, `/v1/around`, `/v1/aggregate`, `/v1/log`, `/v1/render`, `/v1/fn`, `/v1/action/list`, `/v1/action/validate`, and read-only MCP calls) bypass the write mutex and execute concurrently under SQLite WAL.
- Result: concurrent HTTP writers serialize cleanly with zero `store_busy` errors while maintaining strict tailnet peer auth and per-request store isolation (`engine/specs/ont/serve.md` R16).

### Stage 3 (Future — Managed PostgreSQL Backend Target)

- **Target Engine:** **Google Cloud SQL for PostgreSQL 16+ with `pgvector`** (or **AlloyDB for PostgreSQL** if semantic search exceeds 10M vectors and requires ScaNN indexing).
- **Contract Stability Guarantee:** Moving from SQLite (`ont-sql`) to Cloud SQL PostgreSQL is strictly a backend storage-core implementation swap behind `ont`:
  - `ont` CLI subcommands and JSON output formats remain unchanged.
  - `ont serve` HTTP/1.1 `/v1/*` and `/mcp` wire contracts remain unchanged.
  - `ontology/*.schema.json` (`ontology-schema/v1`) remains unchanged.
  - `ap` commands and all agent skills remain unchanged.

## 4. Portable SQL Subset Rules (SQLite <-> PostgreSQL)

To keep Stage 3 migration low-risk and prevent SQLite lock-in across SQL functions, views, and operational tooling, all platform code and schema SQL functions must adhere to this portable subset:

| Concern | SQLite (`ont-sql`, Stages 1–2) | PostgreSQL 16+ (Stage 3 Target) | Portability Rule |
| :--- | :--- | :--- | :--- |
| **JSON scalar extraction** | `json_extract(fields, '$.prop.value')` | `fields->'prop'->>'value'` (JSONB) | Schema views (`object_<type>`, `link_<link>`) encapsulate JSON extraction; SQL functions query views (`object_<type>`), never `heads.fields` directly (`store-sql.md` R33). |
| **JSON array expansion** | `json_each(fields, '$.prop.value')` | `jsonb_array_elements(fields->'prop'->'value')` | Encapsulated in `link_<link>` views; avoid direct raw JSON array walking where a link view exists. |
| **Time arithmetic / dates** | `ont_minutes(a, b)`, `ont_day(t)` (never `strftime` / `julianday`) | SQL functions `ont_minutes(a, b)` & `ont_day(t)` backed by integer arithmetic / `to_timestamp() AT TIME ZONE 'UTC'` (`EXTRACT`/`INTERVAL` equivalents) | `store-sql.md` R33–R34 already forbids `strftime`, `julianday`, `datetime`, `unixepoch`, `->`, `->>` in schema SQL functions; keep using `ont_minutes` and `ont_day`. |
| **Mutations & direct DB access** | `ont action apply` / `ont serve` only | `ont action apply` / `ont serve` only | Agents, `ap`, and operational scripts (except dedicated backup/archive/telemetry tools) **never** read or write raw SQLite files directly; all state changes go through Actions (matching Palantir OSv2 `object-storage-v2-breaking-changes.md:24`). |
| **Pagination & determinism** | Explicit `ORDER BY` required with `LIMIT` (`sql_limit_without_order_by`) | Identical `ORDER BY ... LIMIT` semantics | Never rely on implicit rowid/physical scan order. |
| **Booleans & integers** | `0`/`1` integers in SQLite views | Normalized integer/boolean mapping in view projection | Keep view column projections consistent across backends. |

## 5. Cold Archive Materialization Policy

1. **Retention Window:** `fn_calls` keeps **7 days** online (`called_at >= now - 7d`), and `history`, `action_log` and `action_edits` keep **30 days** (`ingested_at` / `submitted_at` >= `now - 30d`); older rows are archived and deleted daily by `ap-store-archive.timer` (04:10 UTC, `scripts/ap-store-archive --prune --confirm` on `work.sqlite`, `deploy/README.md` "The store's retention"). An `fn_calls` row whose text a kept row with `answer` NULL repeats (the newest row of that `answer_sha256` whose `answer` is not NULL, and the newest such row before the kept row; `engine/specs/ont/store-sql.md` R16) stays, so every kept deduplicated row resolves its text in the store. The timer writes the SQLite file directly: the one named exception to "mutations through `ont` only" (section 4), as a dedicated archive tool; it deletes in transactions of at most 500 rows with a 5 s busy timeout, and the archive files go off the host encrypted with the remote and recipient of `/etc/agent-platform/backup.json`. `--older-than-days` sets the 30-day window.
2. **Heads Immutability:** `heads` and any `history` row referenced by `heads.sequence` are **never** archived-and-pruned, guaranteeing every active or retracted object head retains its backing `history` observation and satisfies `PRAGMA foreign_key_check`.
3. **Materialization Format:** Older rows are materialized as compressed JSON Lines (`*.history.jsonl.gz`, `*.action_log.jsonl.gz`, `*.action_edits.jsonl.gz`, `*.fn_calls.jsonl.gz`; one archived row reads back with `ap-store-archive --read <table>:<key>`) accompanied by a `.sha256` checksum manifest and `.manifest.json` metadata file.
4. **Offload & Recovery Copy Verification:** Before any destructive `--prune --confirm` run in production, archives are verified by full gzip decompression + JSONL line count + SHA-256 match and offloaded to GCS (`--upload-gcs gs://...`) or 30TB Drive (`scripts/ap-drive offload`).
5. **Compaction (optional):** Freed pages are reused by later writes, so the daily timer runs no `VACUUM`; compaction is opt-in with `--vacuum`, which after a verified prune that committed cleanly runs `PRAGMA wal_checkpoint(TRUNCATE);` followed by `VACUUM;` to give disk space back (`--prune` alone no longer vacuums).

## 6. Stage 3 Trigger Thresholds

Migration to **Google Cloud SQL (PostgreSQL 16+) + `pgvector`** (or AlloyDB if >10M vectors) is triggered when **any one** of the following measurable thresholds is reached (monitored by `scripts/ap-storage-check` and operational logs). A met trigger opens a finding: `ap watch` (detector `storage`) opens one finding of severity `act` per trigger in the newest line of `/var/lib/agent-platform/storage-check.jsonl`, and closes it when a newer line no longer holds it (`specs/ap/watch.md` R52):

| Metric | Stage 3 Trigger Threshold | Measurement Source |
| :--- | :--- | :--- |
| **Active/Total Heads** | `heads >= 50,000` | `scripts/ap-storage-check` (`SELECT COUNT(*) FROM heads`) |
| **Database Size** | `db_size >= 500 MiB` | `scripts/ap-storage-check` (SQLite file + WAL size per DB) |
| **Vector Corpus Size** | `vector_chunks >= 150,000` | `scripts/ap-storage-check` (`SELECT COUNT(*) FROM chunks` in `corpus-vectors.sqlite`) |
| **Describe Payload Size** | `describe_bytes >= 235,930` (90% of 262,144 MCP limit) | `scripts/ap-storage-check`: the largest domain's whole describe size, the largest `whole_bytes` of the domains in the index `echo '{}' \| ont --sql-store <store> describe` answers (`engine/specs/ont/read-sql.md` R40); every describe answer is bounded at 131,072 bytes and pages (R41), and `describe_answer_bytes` records the bytes of the `{}` answer itself |
| **Write Contention** | `store_busy >= 5 / week` | `ont serve` / `action_log` refusal telemetry |
| **Deployment Topology** | `multi_host_active_write = true` | Architectural requirement (active-active writers on >=2 hosts) |

Below all six thresholds, Stages 1 + 2 provide fast indexed reads, serialized conflict-free HTTP writes, bounded disk growth via daily cold archiving (7 days of `fn_calls`, 30 days of the logs), and zero added cloud database operational cost.

## 7. Consequences

- **Positive:** Immediate O(log N) filtered reads on `object_<type>` views; zero `store_busy` under concurrent `ont serve` HTTP writers; bounded SQLite growth with verifiable cold archives; objective quantitative trigger for Stage 3 Cloud SQL migration.
- **Trade-offs:** Slight increase in SQLite index space on `heads` (mitigated by per-type partial indexes `WHERE type='<type>' AND retracted=0`); HTTP write throughput in `ont serve` is serialized per server process (acceptable up to Stage 3 triggers and aligned with SQLite's single-writer model and Palantir's Object Data Funnel).

## 8. Amendment (2026-12-18): Stage 3a Local `ap-pg`, `describe_bytes` Reclassification, and PG-Aware Consumers

Basis: `designs/opus-pg-cutover-audit-20261218.md` (audit of `origin/main` `b9c3f704`) and owner decision `pgm-d-q2-list-partition-20261218` (`act-rq-33d17855119df4efc431c5fd9c8167aa`, allowing `LIST` partitioning of `heads` by `object_type`, superseding H4's "no partitions" rule for `heads` only).

1. **`describe_bytes` is reclassified as a discovery-paging trigger, not a Cloud SQL trigger.**
   - `describe_bytes` (255,049 bytes on 2026-12-18T03:20Z) measures schema/discovery payload size and does not change with the storage backend.
   - `pgm-describe-bounded` already pages `describe` answers at 131,072 bytes (`engine/specs/ont/read-sql.md` R40–R41). `scripts/ap-storage-check` continues to report `describe_bytes` and `describe_answer_bytes` for discovery-paging visibility, but a met `describe_bytes` threshold must not be treated as a Cloud SQL migration trigger.
2. **Stage 3 is split into Stage 3a (local `ap-pg`) and Stage 3b (managed Cloud SQL):**
   - **Stage 3a (active target): local `ap-pg` (PostgreSQL 17 + `pgvector`)** on the VPS (`deploy/ap-pg.service`, 1.5 GiB RAM / 1 CPU, Unix-socket peer auth via `backend.json` marker `engine/crates/ont/src/backend.rs:23-37`), with `heads` `LIST`-partitioned by `object_type` per `pgm-d-q2-list-partition-20261218`.
   - **Stage 3b (deferred): Google Cloud SQL for PostgreSQL + `pgvector`** (or AlloyDB if >10M vectors). Deferred until **either** active multi-host writers (`multi_host_active_write = true`, `>=2` hosts) **or** a measured `ap-pg` resource ceiling after cutover. Moving now would not fix `describe_bytes`, while `work.sqlite` is 418.7 MiB (< 500 MiB threshold), Cloud SQL Seoul (~USD 64/month at 1 vCPU / 3.75 GiB, or ~USD 33 shared-core without SLA) exceeds the ~USD 36–40/month credit budget (no card spend rule), and network round-trip latency would worsen per-call planning overhead.
3. **PG-aware telemetry and retention consumers (`pgm-store-consumers-pg`):**
   - `scripts/ap-storage-check` reads `<store_dir>/backend.json` and measures PG-backed domains over the marker's Unix socket (SQLite remains the default without a marker), and defaults vector telemetry to the served corpus release index (`<CORPUS_RELEASES>/current.json` -> `<release_id>/index.sqlite`) instead of the stale 2026-12-08 pre-context `corpus-vectors.sqlite` file.
   - `scripts/ap-store-archive` checks `<store_parent>/backend.json` and fails closed (exit 2, `pg_backend_uses_pg_dump`) for any domain served by PostgreSQL so it never runs SQLite archive/prune/VACUUM against a frozen SQLite file.
   - `deploy/ap-pg-dump.timer` stays daily at `03:40:00 UTC` while `scripts/ap-pg` still holds `KEEP = 3` (avoiding shrinking retention to 45 minutes). After PR #837 merges, tiered dump retention in `scripts/ap-pg` and the 15-minute `ap-pg-dump.timer` cadence (H12 e, `<=15 min` RPO after the 48-hour post-cutover window) land together.

## 9. Amendment (2026-12-21): Local-First PG17 Storage SLOs and Retirement of the 500 MiB Cloud SQL Trigger

Basis: R13 storage data-plane redesign (`p2-u4-storage-slo`). Live local PG17 runs at ~520 MiB with >30 GiB free root, so the legacy 500 MiB `db_mib` Stage 3 Cloud SQL trigger fires false alerts without any real capacity or latency bottleneck.

1. **Retire the default 500 MiB `db_mib` Cloud SQL trigger.**
   - `scripts/ap-storage-check` no longer fires `db_mib` at 500 MiB by default (`--max-db-mib` remains available only as an optional explicit override).
   - `crates/ap/src/watch/storage.rs` and `specs/ap/watch.md#R52` replace `"plan the move to Cloud SQL"` with local-first PG17 storage SLO wording.
2. **Active local-first storage SLOs.**
   - **`root_free_gib_critical` (`< 15.0 GiB`):** always evaluated independently and emits `[act]` even when latency telemetry is missing or hook status is absent.
   - **PG/SQLite growth SLO (`storage_growth_mib_per_day`, default `512.0 MiB/day`):** computed from the prior `--record` line when at least 1 hour older.
   - **`describe_bytes` discovery-paging visibility (`>= 235,930`):** retained as a discovery-paging signal and JSON report field.
   - **Query latency p95 SLO (`latency_p95_ms >= 500.0 ms`, minimum 20 samples):** when fewer than 20 samples are present, `latency_p95` is reported in `unknown_metrics` with `reason: "telemetry_missing"` (`status: "unknown"`). In `ap watch`, non-empty `unknown_metrics` marks family `stage3` unknown so open findings are never auto-closed, while active triggers in `stage3_triggers` (such as `root_free_gib_critical`) are still emitted as `[act]`.
3. **Future scale triggers for Cloud SQL / OSv2 reconsideration.**
   - Cloud SQL or OSv2 migration is rejected at ~520 MiB local PG17 and deferred until at least one measurable condition holds: `multi_host_active_write = true` (`>= 2` active writer hosts), sustained root free disk exhaustion (`< 15.0 GiB`) after cold-archive retention pruning, or sustained query p95 breach (`>= 500.0 ms` with `>= 20` samples) after index and query pushdown optimization.
