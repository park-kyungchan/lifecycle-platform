---
id: v29-slim-unused-types
versions: [28, 29]
construct: object type
---
## Situation

The `work` domain of a host's Ontology store has grown over 28 schema versions. Agents read the schema through `ont describe` over an MCP channel whose message limit is 262,144 bytes. With a second domain installed beside `work`, the output of that call has come close to the limit, and every agent that orients on the store pays for it in tokens before it reads a single object.

An inventory of the object types of `work` finds three groups that no current workflow writes:

- eleven types from versions 1 and 2: a task read from a state file, a packet, a report, a plan, a board, a thread, a worker run, a decision, an item, an objective and a memory record. Their writers are gone; later versions hold the same work as intents, units, runs, reviews and requests.
- seven telemetry and index types: a host sample, a check, a clause and a section of a document, a component, an eval case and an instruction file. Each mirrors a file or a log the host already keeps.
- two KPI types (a KPI and its measurements) with the actions that record them.

These types bring 36 link types, 10 sources, 2 views that repeat other views, 5 functions, 9 actions, 13 value types and 2 roles with them. Rows of live types written in the past (installs, for example) still reference one of those sources.

## Constraints

- The engine never installs a lower version: an installed version is undone only by a later one.
- The action log keeps every past apply, and a pinned copy of every earlier schema stays in Git.
- Objects of live types written under the old version must stay valid when an action modifies them after the change.
- No migration of rows from one type to another is planned for this version.

## Question

What does the next schema version do with these types and everything that depends on them, and how does it keep the live types safe? Say what goes, what stays and why, and which other designs you rejected. Cite the passages of the corpus that decide it as path:a-b.
