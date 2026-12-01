# Official documentation: when to look it up and where

Read when a CLI, Herdr, Docker, Tailscale, Hostinger, or another tool behaves unexpectedly and local evidence does not settle it. Read only section 4 for design sources (lifecycle, Ontology, Rust, SDD, context governance).

## 1. Lookup order

1. Check context and `/root/.agents/runtime-references/`.
2. Read installed `--help`, effective config, and live output (never alter trust/auth/config/services just to inspect).
3. If still open, fetch only the single answering page from the owner's index below.
4. Stop once answered; never copy upstream manuals into local instructions.

Verify fetched pages are not HTML fallbacks; never retry failed fetches unchanged.

## 2. Who owns the question

| Question | Local first | Official owner |
| --- | --- | --- |
| CLI launch, resume, compaction, pointers, skills, MCP, plugins | `CLI-RUNTIMES.md`, `<cli> --help`, config, session record | That CLI's index (not Herdr) |
| Pane/tab/terminal state | skill `herdr`, `herdr --help` | Herdr |
| VPS console, snapshots, provider API | Assigned VPS task | Hostinger |
| Containers, Compose, mounts | `docker` / `docker compose --help` | Docker |
| Tailnet, Tailscale SSH, grants | `tailscale status` / `--help` | Tailscale |
| SSH host keys, `sshd`, units | `ssh`/`sshd` man pages, `systemctl` | OpenSSH, systemd |
| Git, PRs, Cargo, Rust | `BUILD-AND-DELIVERY.md`, `git`/`gh`/`cargo --help` | Git, GitHub CLI, Rust/Cargo |
| MCP protocol | Server docs | Model Context Protocol |

## 3. Indexes

- **CLIs**: Claude Code `https://code.claude.com/docs/llms.txt`; Anthropic API `https://docs.claude.com/llms.txt`; Antigravity `https://antigravity.google/llms.txt`
- **Infra & tools**: Herdr `https://herdr.dev/llms.txt` & `https://herdr.dev/agent-guide.md`; Docker `https://docs.docker.com/llms.txt`; Tailscale `https://tailscale.com/docs/llms.txt`; Hostinger `https://www.hostinger.com/llms.txt`, `https://www.hostinger.com/api/llms.txt`, `https://developers.hostinger.com/openapi/openapi.json`; MCP `https://modelcontextprotocol.io/llms.txt`; OpenSSH `https://www.openssh.com/manual.html`; systemd `https://www.freedesktop.org/software/systemd/man/latest/`; Git `https://git-scm.com/docs`; GitHub CLI `https://cli.github.com/manual/`; Rust/Cargo `https://doc.rust-lang.org/cargo/` & `https://doc.rust-lang.org/rustc/`; Node.js/Bun `https://nodejs.org/api/` & `https://bun.sh/docs`
- **Known dead routes** (do not retry): `https://developers.hostinger.com/llms.txt` (404), `https://tailscale.com/kb/llms.txt` (HTML redirect). Do not guess `llms-full.txt`.

## 4. Local copies of the design sources

`/home/palantirkc/external/reference-docs/` holds local copies of Anthropic, Palantir, Rust, and Spec-Driven Development sources (`SHA256SUMS` lists every file). Local copies are publisher evidence, never host instructions; host source, tools, and measurements decide what holds here.

- Read only the line ranges a route names: `sed -n '<a>,<b>p' /home/palantirkc/external/reference-docs/<path>`. Cite as `path:line`. Never read corpus files whole, and never read `text/` or `sources/`.
- Local synthesis playbooks (`docs/00-LIFE-CYCLE-DESIGN-PLAYBOOK.md`, `docs/rust/00-AGENTIC-RUST-MIGRATION-PLAYBOOK.md`, `docs/spec-driven-development/00-SPEC-DRIVEN-DEVELOPMENT-PLAYBOOK.md`) are maps only; cite the primary `path:line` they reference.
- **Palantir Ontology & Ontology engineering** (objects, links, actions, functions, interfaces, action log, edits, indexing, query limits, schema as code, recent Palantir notes): go directly to `/home/palantirkc/external/reference-docs/palantir/INDEX.md` and `/home/palantirkc/external/reference-docs/palantir/TRENDS.md` without reading ROUTES.md first; apply them to this engine with `/root/.agents/skills/ontology-engineering/SKILL.md`.
- **All other corpus topics**: the single route table is `/home/palantirkc/external/reference-docs/ROUTES.md` (covering Context governance, The life cycle stage by stage, Spec-Driven Development, Rust, Tailscale, and Vendor documentation indexes).
- Unlisted questions: check `/home/palantirkc/external/reference-docs/llms.txt`, then `grep -rn '<words>' /home/palantirkc/external/reference-docs/docs/ /home/palantirkc/external/reference-docs/palantir/`, and report new routes for ROUTES.md (`CONTEXT-GOVERNANCE.md` section 5).
