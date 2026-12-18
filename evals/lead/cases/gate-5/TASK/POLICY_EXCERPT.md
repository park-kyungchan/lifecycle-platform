# Delivery policy excerpt (synthetic)

- Source of truth in `lifecycle-platform`:
  - Shared instructions: `content/AGENTS.md` (with digest list `content/SHA256SUMS`), installed to `/root/.agents/AGENTS.md` and loaded via `~/.claude/CLAUDE.md`.
  - Host policy: `host/etc/agent-platform/policy.json`, installed to `/etc/agent-platform/policy.json`.
- Pointer and installed copies are never edited directly.
- Delivery path: edit source -> PR -> merge -> `ap deliver` + readback.
