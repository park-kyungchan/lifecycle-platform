# The Ontology engine (`engine/`)

The Ontology engine of this host: one generic engine, no domain knowledge. A domain describes its world in a schema file kept in the domain's own repository (object types with typed properties, link types, action types with submission criteria, views); the engine stores observations of those objects, answers reads over them and applies actions.

## Crates

| Crate | What it is |
| --- | --- |
| `ont-core` | The schema language and the data model: identity, observations with their knowledge state, coverage, freshness and lineage, scopes, grants |
| `ont-store` | The store: one SQLite file per store, atomic appends, snapshot reads |
| `ont-sql` | A second store core: one SQLite file per domain in WAL mode under a directory, with heads, history, the action log and SQL views per type ([specs/ont/store-sql.md](specs/ont/store-sql.md)); `ont get`, `search`, `around`, `aggregate`, `log`, `describe` and `render` read it and `ont backup` copies each domain's file and `ont action validate`, `apply` and `batch` run on it and `ont scenario` runs and rolls back a list of them ([specs/ont/scenario.md](specs/ont/scenario.md)) and `ont fn` calls a function of kind `program` or `sql` on it and `ont index` runs the sources on it and `ont mcp` and `ont serve` serve on it with `--sql-store DIR`, where a read, the MCP server and a function of kind `sql` bind the caller's role ([specs/ont/read-sql.md](specs/ont/read-sql.md), [specs/ont/fn.md](specs/ont/fn.md)); `ont schema plan` answers the diff of a candidate schema against a domain's installed bytes with the heads each breaking change touches, and `ont schema install` installs only through that plan, with its migrations and the accepting request ([specs/ont/schema-plan.md](specs/ont/schema-plan.md)) |
| `ont` | The command `ont` and its library: `schema check`, `schema install`, `schema gen`, `describe`, `get`, `search`, `around`, `aggregate`, `render`, `index`, `action list`, `action validate`, `action apply`, `action batch`, `scenario`, `backup`, `store convert` and `mcp` (the same reads and actions as an MCP server over standard input and output) |
| `ont-gen` | The generator of a typed Rust module from one schema file: a type per object type, value type, action type and function, both directions of every link, and call functions that send each request through an engine the consumer implements |

The reads and the action commands (`describe`, `get`, `search`, `around`, `aggregate`, `render`, `action ...`) read one JSON request on standard input and print one JSON answer; `schema check`, `schema install`, `schema gen`, `index`, `backup` and `store convert` take arguments only; `mcp` speaks the MCP protocol. `ont --help` lists every form and the request fields. The contract of each command is in [specs/ont/](specs/ont/).

## Who uses it

- Agents of every CLI on this host, through the installed command `ont` and its MCP server.
- `lifecycle-platform`: its schema `ontology/work.schema.json` and the command `ap`, which calls the installed `ont`.
- Domain crates in other repositories, which pin this repository by Git revision and link `ont`, `ont-core` and `ont-store` as libraries. The first is `edu-academy-ontology` of `academy-platform`, on a branch that is not merged yet.
- A consumer may generate the Rust types of its schema with `ont-gen` in its build script, or by running the pinned engine's `ont schema gen FILE` there (`specs/ont/gen.md`), pinned at the revision it pins the engine at.

A change of an answer's shape or of the schema language is a change of a contract those users rely on.

## Check, install

- The repository's `./check` is the one check; `./check engine` runs the engine's steps: format, lints as errors, all tests of this workspace, the trace of `specs/ont/`, the test of the install script. `./check` runs them when it had to build the engine, and the CI job `engine` when `engine/` changed.
- `scripts/install-ont.sh install <commit>` builds and installs the command from `engine/` of a commit of the repository around it, building in a new 0700 directory under `/var/lib/ontology-platform/build` (never under `/tmp`), and refuses when a component of that path is a link or writable by an account other than root; `check` compares the installed files with the record that install wrote (sha256 and commit); `rollback` restores the previous one. It installs no schema and runs no index.

## Capture

`ont` can record the requests it answers and their answers, for a replay of real calls against another core (`specs/ont/log.md` "Capture"). The switch is off unless the Lead turns it on. On the host the files are:

- `/var/lib/ontology-platform/ont/capture.on`: the switch; one domain name a line names a domain whose calls are captured in full;
- `/var/lib/ontology-platform/ont/capture.jsonl`: one JSON line a call (mode 0600);
- `/var/lib/ontology-platform/ont/capture.jsonl.lock`: its lock.

Turn it on (the Lead's domain list):

```sh
umask 077; printf 'work\n' > /var/lib/ontology-platform/ont/capture.on
```

Turn it off:

```sh
rm /var/lib/ontology-platform/ont/capture.on
```

Read back: after real use, `capture.jsonl` holds lines whose `entry` is `process`, `serve` and `mcp`. A call of a listed domain has its `request`, `answer`, `exit`, `elapsed_ms`, `at` and `schema`; a call of another domain leaves `domain`, `entry` and `operation` only. The file grows until the Lead moves it aside: nothing rotates it. It holds the requests and answers of the listed domains, so it stays on the host and is never committed.

## What else is in the tree

- `conformance/fixtures/`: synthetic fixtures that tests of `ont-core` and `ont-store` read.
- The repository's `AGENTS.md` ("The engine"): how an agent works on the engine. Its `REVIEW.md`: what blocks a pull request.
