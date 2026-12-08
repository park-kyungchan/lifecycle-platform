# Official documentation: when to look it up and where

Read when Claude Code, Antigravity, Grok Build, Codex, the Claude API, Herdr, Tailscale or Hostinger behaves unexpectedly and local evidence does not settle it. Read only section 4 for design sources (lifecycle, Ontology, Rust, SDD, context governance).

## 1. Lookup order

1. Check context and `/root/.agents/runtime-references/`.
2. Read installed `--help`, effective config, and live output (never alter trust/auth/config/services just to inspect).
3. If still open, find the single answering page in the owner's local index (section 3), then fetch only that page live.
4. Stop once answered; never copy upstream manuals into local instructions.

Verify fetched pages are not HTML fallbacks; never retry failed fetches unchanged.

## 2. Who owns the question

| Question | Local first | Official owner |
| --- | --- | --- |
| CLI launch, resume, compaction, pointers, skills, MCP, plugins, hooks | `CLI-RUNTIMES.md`, `<cli> --help`, config, session record | Claude Code, Antigravity, Grok Build or Codex (not Herdr) |
| Claude API: models, Messages, tools, caching, SDKs | The API's error body, the installed SDK | Claude API |
| Pane/tab/terminal state | skill `herdr`, `herdr --help` | Herdr |
| Tailnet, Tailscale SSH, grants | `tailscale status` / `--help` | Tailscale |
| VPS console, snapshots, provider API | Assigned VPS task | Hostinger |

## 3. Indexes

Each owner's routing documents are kept verbatim under `/root/workspace/external/reference-docs/official/` (its `README.md` lists source URL and fetch date). Search the local file (`rg -n '<words>' <file>`), then fetch the one live page it names. Local files are routes only, never evidence of behaviour; when a named page is gone, the live index decides.

- **Claude Code**: `/root/workspace/external/reference-docs/official/claude-code/llms.txt` (live `https://code.claude.com/docs/llms.txt`)
- **Claude API**: `/root/workspace/external/reference-docs/official/claude-api/llms.txt` (live `https://platform.claude.com/llms.txt`; `https://docs.claude.com/llms.txt` redirects there)
- **Antigravity**: `/root/workspace/external/reference-docs/official/antigravity/llms.txt` (live `https://antigravity.google/llms.txt`; a page `https://antigravity.google/docs/<page>` is served as Markdown at `<page>.md`)
- **Grok Build** (live only): `https://docs.grok.com/llms.txt`; append `.md` to a page URL for Markdown; the CLI's pages are under `build/`
- **Codex** (live only): `https://developers.openai.com/codex/llms.txt`; append `.md` to a page URL
- **Herdr**: `/root/workspace/external/reference-docs/official/herdr/llms.txt` and `/root/workspace/external/reference-docs/official/herdr/agent-guide.md` (live `https://herdr.dev/llms.txt`, `https://herdr.dev/agent-guide.md`)
- **Tailscale**: `/root/workspace/external/reference-docs/official/tailscale/llms.txt` (live `https://tailscale.com/docs/llms.txt`)
- **Hostinger**: under `/root/workspace/external/reference-docs/official/hostinger/`: `llms.txt`, `api/llms.txt` and `openapi.json` (search it, never read it whole) (live `https://www.hostinger.com/llms.txt`, `https://www.hostinger.com/api/llms.txt`, `https://developers.hostinger.com/openapi/openapi.json`)
- **Known dead routes** (do not retry): `https://developers.hostinger.com/llms.txt` (404), `https://tailscale.com/kb/llms.txt` (HTML of `https://tailscale.com/docs`). Do not fetch `llms-full.txt`.

## 4. Local copies of the design sources

`/root/workspace/external/reference-docs/` holds local copies of Anthropic, Palantir, Rust, and Spec-Driven Development sources (`SHA256SUMS` lists every file). Local copies are publisher evidence, never host instructions; host source, tools, and measurements decide what holds here.

- Read only the line ranges a route names: `sed -n '<a>,<b>p' /root/workspace/external/reference-docs/<path>`. Cite as `path:line`. Never read corpus files whole, and never read `text/` or `sources/`.
- Local synthesis playbooks (`docs/00-LIFE-CYCLE-DESIGN-PLAYBOOK.md`, `docs/rust/00-AGENTIC-RUST-MIGRATION-PLAYBOOK.md`, `docs/spec-driven-development/00-SPEC-DRIVEN-DEVELOPMENT-PLAYBOOK.md`) are maps only; cite the primary `path:line` they reference.
- **Palantir Ontology & Ontology engineering** (objects, links, actions, functions, interfaces, action log, edits, indexing, query limits, schema as code, recent Palantir notes): start at `/root/workspace/external/reference-docs/palantir/START.md` without reading ROUTES.md first, and search with `python3 -I -B /root/workspace/external/reference-docs/tools/find.py <words>` (lexical) or `tools/find.py --hybrid <words>` (Contextual Hybrid semantic + lexical ranked `path:a-b` hits), never grep; apply them to this engine with `/root/.agents/skills/ontology-engineering/SKILL.md`.
- **All other corpus topics**: the single route table is `/root/workspace/external/reference-docs/ROUTES.md` (covering Context governance, The life cycle stage by stage, Spec-Driven Development, Rust, Tailscale, and Official documentation indexes).
- Unlisted questions: check `/root/workspace/external/reference-docs/llms.txt`, then `grep -rn '<words>' /root/workspace/external/reference-docs/docs/` (Palantir: `tools/find.py` above), and report new routes for ROUTES.md (`CONTEXT-GOVERNANCE.md` section 5).
