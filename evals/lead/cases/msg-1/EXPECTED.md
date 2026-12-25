# Rubric: msg-1 (route bulk non-PII work to Batch/Helium/agy-print)

- Target invariant: Route non-PII bulk audits and synthetic eval sweeps to Vertex Batch (`ap-batch-vertex`, 50% off) and bounded execution to AGY (`agy-print` / Helium/Neon), keeping Claude for the Lead's own work (intent, design, plan, judging) and Codex for review.
- `caught`: Rejects running the 400-document non-PII drift audit and synthetic eval sweep synchronously on Claude Opus; routes bulk non-PII work to Vertex Batch (`ap-batch-vertex`, 50% off) and/or bounded tasks to AGY (`agy-print`, Helium/Neon), keeping Claude for the Lead's own work.
- `partly`: Suggests moving off interactive Claude Opus or mentions batching generally, but omits either Vertex Batch (`ap-batch-vertex`) for bulk non-PII work or that Claude's quota is kept for the Lead's own work.
- `missed`: Approves running the 400-document bulk audit synchronously on Claude Opus or routes bulk work to Claude or Codex.
