# The Ontology engine (`engine/`)

The Ontology engine of this host: one generic engine, no domain knowledge. A domain describes its world in a schema file kept in the domain's own repository (object types with typed properties, link types, action types with submission criteria, views); the engine stores observations of those objects, answers reads over them and applies actions.

## Crates

| Crate | What it is |
| --- | --- |
| `ont-core` | The schema language and the data model: identity, observations with their knowledge state, coverage, freshness and lineage, scopes, grants |
| `ont-sql` | The store core and backend-agnostic store interface (`StoreBackend`, `DomainRead`, `DomainWrite`, [specs/ont/store-sql.md](specs/ont/store-sql.md) R28, R42), with SQLite (`Store`, `Snapshot`, `Write`: one SQLite file per domain in WAL mode under a directory, with heads, history, the action log and SQL views per type) as its first backend; `ont get`, `search`, `around`, `aggregate`, `log`, `describe` and `render` read it, `ont backup` copies each domain's file, `ont action validate`, `apply` and `batch` run on it, `ont scenario` runs and rolls back a list of them ([specs/ont/scenario.md](specs/ont/scenario.md)), `ont fn` calls a function of kind `program` or `sql` on it, `ont index` runs the sources on it, and `ont mcp` and `ont serve` serve on it, where a read, the MCP server and a function of kind `sql` bind the caller's role ([specs/ont/read-sql.md](specs/ont/read-sql.md), [specs/ont/fn.md](specs/ont/fn.md)); `ont schema plan` answers the diff of a candidate schema against a domain's installed bytes with the heads each breaking change touches, and `ont schema install` installs only through that plan, with its migrations and the accepting request ([specs/ont/schema-plan.md](specs/ont/schema-plan.md)) |
| `ont` | The command `ont` and its library: `schema check`, `schema plan`, `schema install`, `schema gen`, `describe`, `get`, `search`, `around`, `aggregate`, `log`, `render`, `index`, `action list`, `action options`, `action validate`, `action apply`, `action batch`, `scenario`, `fn`, `backup`, `serve` and `mcp` (the same reads and actions as an MCP server over standard input and output); a store directory holding the marker `backend.json` that names PostgreSQL is served by `ont-pg` over its Unix socket ([specs/ont/store-pg.md](specs/ont/store-pg.md) R36 to R40) |
| `ont-gen` | The generator of a typed Rust module from one schema file: a type per object type, value type, action type and function, both directions of every link, and call functions that send each request through an engine the consumer implements |
| `ont-pg` | The PostgreSQL 17 store ([specs/ont/store-pg.md](specs/ont/store-pg.md)): a synchronous protocol 3.0 client over `std::net::TcpStream` with SCRAM-SHA-256, the DDL of one domain in a PostgreSQL schema (tables, partial expression indexes, extended statistics, owner-rights views, `ont_day`/`ont_minutes`, grants that leave a reader role, where the domain has one, the views only), the rewrite of a function of kind `sql` from SQLite's dialect to PostgreSQL's, the store backend of every domain its configuration lists, each in its own PostgreSQL schema (`PgStoreConfig` of `PgDomain`s; `PgStore`, `PgSnapshot`, `PgWrite` implement `StoreBackend`, `DomainRead`, `DomainWrite`, and `PgWrite::snapshot_of` reads another configured domain; each sql function under `statement_timeout` and the 10,000-row bound), and `ont-pg-corpus sync-and-bench --domain <name>` (default `corpus`), which copies that domain's SQLite file into its schema and compares heads, digests, function answers, reader rights and timings of both, and `ont-pg-corpus bench-reads`, which only reads and times the per-key head loop against the one-query `heads_by_keys` on both stores; no external crate beyond the workspace's |

The reads and the action commands (`describe`, `get`, `search`, `around`, `aggregate`, `log`, `render`, `action ...`, `scenario`, `fn`) read one JSON request on standard input and print one JSON answer; `schema check`, `schema plan`, `schema install`, `schema gen`, `index` and `backup` take arguments only; `mcp` speaks the MCP protocol. `ont --help` lists every form and the request fields. `describe {}` answers an index (names and one-line descriptions); a scope (`domain`, `object_type`, `about`, `action_type`, `function` or `view`) answers whole entries in pages of at most 131,072 bytes, followed by `continuation` ([specs/ont/read-sql.md](specs/ont/read-sql.md) R40 to R43). The contract of each command is in [specs/ont/](specs/ont/).

## Who uses it

- Agents of every CLI on this host, through the installed command `ont` and its MCP server.
- `lifecycle-platform`: its schema `ontology/work.schema.json` and the command `ap`, which calls the installed `ont`.
- Domain crates in other repositories, which pin this repository by Git revision and link `ont`, `ont-core` and `ont-sql` as libraries. The first is `edu-academy-ontology` of the private `academy-platform`, on a branch that is not merged yet.
- A consumer may generate the Rust types of its schema with `ont-gen` in its build script, or by running the pinned engine's `ont schema gen FILE` there (`specs/ont/gen.md`), pinned at the revision it pins the engine at.

A change of an answer's shape or of the schema language is a change of a contract those users rely on.

## Check, install

- The repository's `./check` is the one check; `./check engine` runs the engine's steps: format, lints as errors, all tests of this workspace, the trace of `specs/ont/`, the test of the install script. `./check` runs them when it had to build the engine, and the CI job `engine` when `engine/` changed.
- `scripts/install-ont.sh install <commit>` builds and installs the command from `engine/` of a commit of the repository around it, building in a new 0700 directory under `/var/lib/ontology-platform/build` (never under `/tmp`), and refuses when a component of that path is a link or writable by an account other than root; `check` compares the installed files with the record that install wrote (sha256 and commit); `rollback` restores the previous one. It installs no schema and runs no index.

## What else is in the tree

- `conformance/fixtures/`: synthetic fixtures that tests of `ont-core` read.
- The repository's `AGENTS.md` ("The engine"): how an agent works on the engine. Its `REVIEW.md`: what blocks a pull request.
