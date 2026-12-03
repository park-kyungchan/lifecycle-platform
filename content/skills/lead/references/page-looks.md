# Page looks

Read in design mode before the page of a unit of class `contract` or `effect` is written, when `ap unit write` ends, and before `ap unit ready`.

## 1. When a page is looked at

`ap unit write <key>` looks at the page it wrote (`specs/ap/unit-write.md` R9). After its `accept`, make the unit ready (`ap unit ready <key>`) and start no look. Start a page look (`ap unit review <key>`) only after you amended a field of the page yourself (`ap unit amend`), or with `--again <reason>` (the member `again`) whose reason names the fact that moved since the closed look: a base commit, a merged dependency, a design line. Without it, a look at a digest that has a closed `accept` or `repair` is refused `already_reviewed`.

## 2. The readings before a page is written

Before the page of a unit of class `contract` or `effect` is written, ask the design owner (who wrote the design the intent links) for the unit's readings: each phrase of the objective that has more than one reading, with the design line that decides it. Put the answer into the unit's `notes` (`ap unit amend`) as one line that begins with the owner's name and the UTC time of the answer, before the first writer run.

Bring to the design owner, in one message of at most five questions: a report line `blocking <kind>: decision needed:`, a stop `page_cannot_hold`, and a sentence of a writer's `interface` that reads the objective (a contradiction it names, a choice it makes where the objective leaves room). The answer's note line goes into the `notes` before the writer starts again.

## 3. Before ready

Read `What I could not check` of the report that accepted the page. Each line that names a fixture, an install or a program's behaviour: run it where it changes nothing (a scratch store, a copy under `mktemp -d`) and keep its output, or write it into the `notes` for the implementer. Then `ap unit ready <key>`.
