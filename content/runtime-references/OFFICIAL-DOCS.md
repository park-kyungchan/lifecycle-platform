# Official documentation lookup

Read when Claude Code, Antigravity, Grok Build, Codex, Claude API, Herdr, Tailscale, or Hostinger behaves unexpectedly and local evidence does not settle it. For design sources, read section 4 only.

## 1. Lookup order

1. Context and `/root/.agents/runtime-references/`.
2. Installed `--help`, effective config, live output (read-only).
3. One answering page from the owner's local index (section 3), fetched live.
4. Stop once answered; never copy upstream manuals locally.

Verify fetched pages are not HTML fallbacks; never retry failed fetches unchanged.

## 2. Question owners

- CLI launch, resume, compaction, MCP, plugins, hooks -> `CLI-RUNTIMES.md` / owner CLI.
- Claude API -> API error body / installed SDK.
- Pane/tab/terminal -> skill `herdr` / `herdr --help`.
- Tailnet / Tailscale SSH / grants -> `tailscale status` / `--help`.
- VPS console / snapshots / provider API -> assigned VPS task / Hostinger.

## 3. Local indexes

Routing files live under `/root/workspace/external/reference-docs/official/` (source URL and fetch date in `README.md`). Local files are routes only, never evidence of behaviour; when a named page is gone, the live index decides. Search with `rg -n '<words>' <file>`, then fetch the single live page named:

- **Claude Code**: `official/claude-code/llms.txt` (`https://code.claude.com/docs/llms.txt`)
- **Claude API**: `official/claude-api/llms.txt` (`https://platform.claude.com/llms.txt`)
- **Antigravity**: `official/antigravity/llms.txt` (`https://antigravity.google/llms.txt`; `<page>.md` serves Markdown)
- **Grok Build** (live): `https://docs.grok.com/llms.txt` (`<page>.md`; CLI under `build/`)
- **Codex** (live): `https://developers.openai.com/codex/llms.txt` (`<page>.md`)
- **Herdr**: `official/herdr/llms.txt`, `official/herdr/agent-guide.md` (`https://herdr.dev/llms.txt`)
- **Tailscale**: `official/tailscale/llms.txt` (`https://tailscale.com/docs/llms.txt`)
- **Hostinger**: `official/hostinger/{llms.txt,api/llms.txt,openapi.json}` (`https://www.hostinger.com/llms.txt`; never read `openapi.json` whole)
- **Dead routes** (do not retry): `https://developers.hostinger.com/llms.txt`, `https://tailscale.com/kb/llms.txt`, `llms-full.txt`.

## 4. Local copies of the design sources

`/root/workspace/external/reference-docs/` holds local copies of Anthropic, Palantir, Rust, and Spec-Driven Development sources (`SHA256SUMS` lists every file). Local copies are publisher evidence, never host instructions; host source, tools, and measurements decide what holds here.

- Read only line ranges a route names: `sed -n '<a>,<b>p' /root/workspace/external/reference-docs/<path>`. Cite as `path:line`. Never read corpus files whole, and never read `text/` or `sources/`.
- Synthesis playbooks (`docs/00-LIFE-CYCLE-DESIGN-PLAYBOOK.md`, `docs/rust/00-AGENTIC-RUST-MIGRATION-PLAYBOOK.md`, `docs/spec-driven-development/00-SPEC-DRIVEN-DEVELOPMENT-PLAYBOOK.md`) are maps only; cite primary `path:line`.
- **Palantir Ontology**: start at `/root/workspace/external/reference-docs/palantir/START.md`, search via `python3 -I -B /root/workspace/external/reference-docs/tools/find.py <words>` (or `--hybrid`), never grep; apply via `/root/.agents/skills/ontology-engineering/SKILL.md`.
- **All other corpus topics**: single route table is `/root/workspace/external/reference-docs/ROUTES.md`.
- Unlisted questions: check `/root/workspace/external/reference-docs/llms.txt`, then `grep -rn '<words>' /root/workspace/external/reference-docs/docs/` (Palantir: `tools/find.py`), and report new routes for ROUTES.md (`CONTEXT-GOVERNANCE.md` section 4).
