# Which repository owns what

Read this when you do not know where a fact or a piece of code lives. For the state of the work ask `ap status --brief`.

| Area | Repository | Installed at |
| --- | --- | --- |
| `ap`, the shared instructions (`content/`), the schema of the work store (`ontology/`), evaluations, delivery | `lifecycle-platform` | `/usr/local/bin/ap`, `/root/.agents/`, `/var/lib/agent-platform/` |
| The Ontology engine, which knows no domain (`engine/`) | `lifecycle-platform` | `/usr/local/bin/ont`, `/var/lib/ontology-platform/` |
| Policy and host configuration (`host/`, `deploy/`) | `lifecycle-platform` | `/etc/agent-platform/`, systemd units |
| The Academy: lessons, memory, sources and its skills | `academy-platform` | its own scripts and `/root/.agents/skills/` |
| The design sources | `lifecycle-corpus` | `/root/workspace/external/reference-docs/` |

- `map.json` at the root of `lifecycle-platform` names each component with its directory, entry, specification and tests. Names follow `NAMING.md`.
- A checkout under `/root/workspace/platforms/` can lag. Fetch, then read `git -C /root/workspace/platforms/<repo> show origin/main:<path>`, and search with `git grep` in the repository you mean, never over the whole host.
- Repositories in `/root/workspace/projects/`, `/root/workspace/private/` and the directories of student records are private custody: open one only when the task names it.
- `/root/workspace/archive/INDEX.md` serves recovery only and holds no rule that is in force.
- Analysis tools are in `/root/workspace/tools/`. Reading a program is allowed when the task names it; attaching to a running one or capturing its traffic needs the user's word each time.
