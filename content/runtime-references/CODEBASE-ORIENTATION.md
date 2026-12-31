# What lies where, and its name

Read this when you do not know where a fact, a piece of code or the papers of a work live, and before you make a directory, a branch or a name.

## Repositories

| Area | Repository | Installed at |
| --- | --- | --- |
| `ap`, the shared instructions (`content/`), the schema of the work store (`ontology/`), evaluations, delivery | `lifecycle-platform` | `/usr/local/bin/ap`, `/root/.agents/`, `/var/lib/agent-platform/` |
| The Ontology engine, which knows no domain (`engine/`) | `lifecycle-platform` | `/usr/local/bin/ont`, `/var/lib/ontology-platform/` |
| Policy and host configuration (`host/`, `deploy/`) | `lifecycle-platform` | `/etc/agent-platform/`, systemd units |
| The Academy: lessons, memory, sources and its skills | `academy-tools` | its own scripts and `/root/.agents/skills/` |
| The design sources | `lifecycle-corpus` | `/root/workspace/external/reference-docs/` |

- The old `academy-platform` is private, holds the history before `academy-tools`, and takes no new work.

- `map.json` at the root of `lifecycle-platform` names every component with its files, specification and tests.
- Search with `git grep` in the repository you mean, never over the whole host.
- Repositories in `/root/workspace/projects/`, `/root/workspace/private/` and the directories of student records are private custody: open one only when the task names it.
- Analysis tools are in `/root/workspace/tools/`. Reading a program is allowed when the task names it; attaching to a running one or capturing its traffic needs the user's word each time.

## The directory of a program

`/root/workspace/work/AGENTS.md` lists the programs. A program has one directory and one intent, and an outcome is a criterion of that intent. A new program gets its directory and its row in that table once the user has confirmed its intent. Nothing else stands at the top of its directory:

| Path | What it is | What ends it |
| --- | --- | --- |
| `AGENTS.md` | ten lines: for whom, repository, intent, what must not be done; no state | the program |
| `wt/<name>/` | a worktree | its merge |
| `try/<outcome>/` | the **task directory** of one criterion: designs, plans, orders, rounds of an interview, trials, reviews | its criterion; then it goes to the archive and is not deleted |
| `real/` | private rows, mode 0700; named so and nowhere else, because the copies and guards know the name | the user's word |

- Put no `CLAUDE.md` beside that `AGENTS.md`: Claude Code then no longer reads the `AGENTS.md` above it, nor in a worktree below it that of the repository; other CLIs do not read it at all.
- A worktree sees neither file. What must not be done there stands in the repository's `AGENTS.md` and in the order of the worker.
- The user's words, intent, criteria, decisions, the next step, holds and verdicts stand in the store. So there is no file of state (but the one page `lead/ROUND.md` of the head Lead), no letter to a successor, no second list of work and no copy of a rule; a tool that is used twice goes into a repository.
- A finished work lies under its old name in `/root/workspace/archive/`; else `/var/lib/agent-platform/deliver/lifecycle-platform/scripts/ap-shelf find <name>` names its place. Nothing in the archive is a rule in force.

## Names

- Branch: `<short>/<topic>`, where short is `ap` or `ont` (lifecycle), `edu` (Academy) or `lead`. A binary, a crate or a server is `<short>-<role>`, its tool `<server>_<object>_<verb>`.
- A skill is lower-case with hyphens and without a date, a design `docs/designs/<topic>.md`. Older names that differ stay as they are and are no pattern.
