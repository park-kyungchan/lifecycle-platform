# DESIGN: corpus-lifecycle-improvement

Written 2026-12-13T02:00Z by the design Lead (session 14bf3ab9, Claude Fable 5.2; Lead by request act-rq-77a348d7) on lifecycle-platform origin/main d3034c35 and lifecycle-corpus 73c3c7c (the installed checkout /root/workspace/external/reference-docs). Every corpus citation below is read at 73c3c7c. "measured" = a run of the evaluation of 2026-12-12 whose report, scripts and results are committed beside this record under docs/designs/corpus-lifecycle-improvement/ (EVAL.md, e*.py, out/; "out/" below is that directory's); "read today" = read by this Lead on 2026-12-13.

## 0. Verified facts, user decisions, departures

Facts:
- read today: the intent is confirmed by the user (act-rq-77a348d7, 2026-12-13T01:50Z), entry mode design_first, five open criteria, no unit; corpus-retrieval is confirmed with cr-eval-gold and cr-transcript-check merged and owing use, its later units deferred by its design record (../ws-corpus-retrieval/DESIGN-corpus-retrieval.md section 8 and 10); lifecycle-corpus PR 90 is open and draft at 31f03ff.
- measured: the installed call tools/find.py ANDs every word within 3 lines (tools/find.py:16) and searches two roots offline (tools/find.py:76); on the committed gold set it hits 2 of 25 at rank 10. BM25 with OR over the same 58,061 chunks hits 18 of 25 (20 without transcripts), offline, 28 ms a query (out/e1_bm25_decompose.json). The baseline therefore measures the query rule, not the corpus.
- measured: semantic search needs Vertex at query time and fails with no network on the VPS and on the PC (no gcloud there). An open local model (multilingual-e5-small, CPU, full corpus on the PC) is level with BM25 in English (hit at 10 without transcripts: BM25 20, semantic 17, hybrid 18 of 25), finds 4 of 25 questions written in Korean and 0 of 10 first-proof questions in Korean (out/e9_pc_local_semantic.json). A Korean question with no Latin term has no lexical token (0 of 25).
- measured: the index /var/lib/agent-platform/corpus-vectors.sqlite (57,921 chunks, built 2026-12-08, unchanged today) is one file written in place, deletions first (tools/build_embeddings.py:938-943, :1034); its meta names model, dimension and dtype only: no corpus commit, recipe or build id (out/e3_vector_index_audit.json). A semantic hit clamps a stored range to the current file and does not compare digests (tools/find.py:1264). Consequences reproduced on fixtures (out/e7_current_tools_e2e.json): a revised page returns the old range over different text with no warning; a build that fails in its second wave leaves a serving file equal to neither release; a copy taken before a withdrawal keeps answering; a page moved to a new URL becomes a second copy while the first stays searched (specs/refresh.md:24, R13).
- measured: 371 of 372 corpus citations in origin/main of the platform repositories still name the text they named when written; one has shifted (docs/designs/sdd-hybrid-lifecycle.md:67). One real refresh (377 changed copies, 2026-12-05) left 2.1% of the old lines at their line number; 334 of those 377 changes were made by this corpus's converter, not by the publisher; every old revision is recoverable from Git and palantir/raw/superseded (out/e2b_citation_drift.json, out/e2c_revision_impact.json).
- measured on a throwaway store (ont 0.1.0 ed052d5b, the installed binary today): corpus decisions run as actions with refusals (not_granted, role_not_admitted, submission_criteria), idempotent retry (already_applied, request_id_reused), stale-write refusal (revision_conflict) and an audit log; the actor is logged self_reported; a caller that claims no role reads every type; a type with 12,000 objects refuses aggregate and around (result_too_large; engine/specs/ont/read.md R30, R72); a criterion cannot read through two references; there is no vector property (out/e4_ont_scenarios.json; content/skills/ontology-engineering/references/engine-map.md, rows engine-data and engine-security).
- measured: the same index in a local PostgreSQL 17 + pgvector container reconciles row for row, answers exact top-10 as the SQLite backend does, loses recall under a class filter with the approximate index (0.88 documentation only, 0.79 talk transcripts only), enforces withdrawal for a second database role by row-level security, switches and rolls back a release in one transaction, and runs under a 600 MB cap (out/e8_pgvector_parallel.json, out/e8b_pg_small_memory_and_restore.json).
- read today: ap-batch-claude describes caps and a ledger (25 USD a day; jobs drift, evals, merge-review, mining); ap-batch-vertex describes caps null and ledger null. The store's pool claude-max-api-monthly reads 0 percent although the user says the credit arrived: the reading is stale.
- Palantir, documentation class: the Ontology represents decisions, not simply data (palantir/docs/foundry/architecture-center/ontology-system.md:13), by data, logic, action and security (:25-33), with security reconciled per interaction for humans and agents (:49-51); it is not a raw write-through of sources and is validated by tasks with people and agents (palantir/docs/foundry/ontology/ontology-design-validation.md:15-19); chunks are objects linked to their original (palantir/docs/foundry/ontology/document-processing.md:35) with embeddings as a vector property (palantir/docs/foundry/ontology/using-palantir-provided-models-to-create-a-semantic-search-workflow.md:19, :37); read policies do not follow exports (palantir/docs/foundry/object-permissioning/object-security-policies.md:17-19); the action log captures who decided what and when (palantir/docs/foundry/action-types/action-log.md:11-14, :28).

User decisions (requests routed to the intent):
- Interview answers 1 to 10 accepted (rounds 1 and 2, 2026-12-12).
- act-rq-7d28de48: the 20 TiB Drive of the AI Ultra account is available; Cloud SQL is not used if its minimum alone passes 40 USD a month; try locally.
- act-rq-30ae861e: check the PC's resources and use them fully.
- act-rq-77a348d7: the free-trial credit applies to Vertex; with no interview left, continue the work; the Claude API credit has arrived.
- Round 3 (questions 11 to 15), defaults taken under act-rq-77a348d7: one portable release for VPS and PC; Korean by the reader's translation, a larger local model only after a sealed comparison; the sealed set outside the public repository; withdraw is a status, purge needs the owner's word; the first paid pilot is at most 5 USD from credit pools, on a runner with a cap and a ledger.

Departures from accepted answers, each by a later word of the user or by measurement:
- Answer 10 placed structured query and search in Cloud SQL + pgvector. Departed: no Cloud SQL for the corpus (act-rq-7d28de48; the SLA-covered minimum is about 52 USD a month by the quoted tariff). The stored answer 10 is amended.
- Answer 6 named the hierarchy publisher/feed, source item, revision, evidence span. Kept, with two additions the data forces: a revision is split into the source version (what the publisher served) and the rendition (what our converter made of it), and an evidence span is an address, not a stored object; only a citation is stored.
- Answer 9 exposed evidence and search rows through the Ontology. Narrowed for the first waves: decisions and items are Ontology objects; chunks and vectors stay rows of a release (the engine cannot hold them: section 2, findings).
- The intent's criterion baseline "2 of 25" stays as a fact of 2026-12-12 and is not a threshold for anything in this design.

## 1. Use

First users: a LifeCycle Lead who judges the PostgreSQL/Ontology transition with Palantir primary evidence, and a network-limited reviewer stage that must reproduce the Lead's citations. Route: the one offline call of tools/find.py (corpus-retrieval's) for finding, tools/cite.py for pinning and resolving, on the VPS and inside a stage on the PC. The first run of cl-release-read withdraws nothing on this host: it reissues inside a scratch releases directory made from a copy of release 1 and leaves the served pointer untouched. Real runs that prove use: (1) the design attack of postgresql-ontology-migration's design, run as a stage with the network closed, resolves every corpus citation of that design at its pin and reports none unresolved; (2) the same resolve on the PC replica gives the same answers; (3) the first withdrawal ruling of a real item (candidate: one of the 59 mirror pairs of palantir/writing) disappears from the next call on both hosts.

## 2. Decision

One sentence: the corpus is served as immutable, content-addressed releases built from Git, read through one offline call that refuses what a release does not vouch for; the decisions about it (release, withdrawal, citation) are Ontology actions in a domain of its own; identity is fixed in the registries the refresh tools already write.

### 2.1 One authority per fact

| Fact | Authority | Derived from it |
| --- | --- | --- |
| What a publisher served, and our rendition of it | Git of lifecycle-corpus (the copy at a commit, its line of SHA256SUMS, raw files, raw/superseded) | releases, the index, replicas |
| Item identity, aliases, publisher state, who changed a copy | the registries under <root>/index/ in Git, written only by the refresh tools | a rendered items file; source-owned Ontology objects |
| Which release is the published one; that an item is withdrawn or restored; that a passage was cited for a decision | the Ontology domain corpus, by actions | the withdrawn list of a release; the citation report |
| What a host serves now | that host's pointer file, read from the host | host observations |
| Search rows (chunks, vectors, lexical index) | none: rebuilt from a corpus commit and a recipe | — |

No table mirrors Git, and no derived store is migrated: a PostgreSQL + pgvector copy is made by importing a release by its manifest. cl-pg-import (section 4) commits that import with its reconciliation, restore and rollback, rehearsed on a local disposable PostgreSQL as out/e8_pgvector_parallel.json was, so the migration Lead runs it against whatever PostgreSQL the operational store ends on, before or after that cutover.

### 2.2 The release

A release is a directory <releases>/<release_id>/ holding the index files and manifest.json. release_id is the first 16 hex digits of the SHA-256 of the manifest's canonical JSON without its own id, and the manifest holds no wall-clock value: built_at is the index's own build time (its meta) and a reissue keeps its parent's. So the same inputs give the same release and a retry publishes nothing new. The manifest names: the corpus commit and the SHA-256 of SHA256SUMS at that commit (the per-file digests are that file, not copied); each index file with bytes and SHA-256; the recipe (chunker and prefix version, embedding model, dimension, dtype, lexical tokenizer); counts by root and class; the evaluation result that admitted it (gold digest, hits by class, authority defects); the parent release; built_at; coverage (the indexed files whose stored digest differs from the commit's SHA256SUMS line, which the reader will drop, and the candidate files the index does not hold); and withdrawn, the list of paths excluded, each with its ruling and, from cl-identity on, its item key (the reader stays path-based: a reissue expands an item to its paths). A build copies the index into a new directory and never opens a served one for writing; no manifest points at a file outside its directory. <releases>/current.json is the host's pointer, replaced by one rename: the served release, the one it replaced, when it was switched, and not_after, which is null on the primary (the host where rulings are applied and releases are built: it never expires) and is set on a replica by each sync to the time until which that copy may answer without having asked the primary again. <releases> is /var/lib/agent-platform/corpus-releases unless the environment variable CORPUS_RELEASES or an argument names another directory, which every test does. /var/lib/agent-platform/corpus-vectors.sqlite stays the builder's working file and is read by no call once a release is served.

The reader's rules (in the retrieval call, added through one module so that corpus-retrieval's work on ranking is not rewritten):
- a semantic row is returned only when the digest stored with it (the digest of the file it was built from) is the digest of the working copy's file now; otherwise it is dropped and one line counts the dropped (the reproduced silent retarget becomes a visible stale count). A lexical hit is computed from the working copy's bytes at the call and needs no such check;
- a hit whose path a withdrawn entry names is dropped, lexical or semantic;
- when the host's pointer holds a not_after and it has passed, the call refuses (exit 4, naming the release and the sync command) unless --expired-ok is given, which prints the same line first: a replica cannot answer indefinitely from a state the primary has left. The primary's pointer holds none, so no call on the VPS ever stops for age; release status warns from three days before a replica's not_after;
- with no release installed the call answers as today from the working copy and says so: the lexical side needs no index.

Withdrawal therefore reaches every host as a new manifest over the same index files (a reissue: seconds, no rebuild), and reaches a disconnected replica by expiry at the latest. Immediacy on a replica is not promised; the bound is the replica's not_after, set by cl-replica's sync (default 14 days after the sync). Until cl-replica exists no host has a not_after, and the rule is exercised by tests only.

### 2.3 Citations

A citation is path:a-b@<first 12 hex of the file's SHA-256 when cited>. tools/cite.py pin writes it from the working copy; resolve answers one of exact, moved <new range> (the same normalized lines found once in the current rendition), changed (the path still exists; the lines are not found) or unresolved, reading the old bytes from Git history and raw/superseded by digest; check runs resolve over files given to it. The unpinned form stays readable and resolves as "unpinned" with the present range checked only. Only cited spans are ever materialized; nothing stores every span of the corpus.

### 2.4 Identity

The registries gain, per copy: item (publisher's native id where one exists: video id, post id; else the first-seen canonical URL), aliases (URLs that redirected to it or carried it before), publisher_state (listed, removed, unlisted) and duplicate_of (one work at two URLs). A change record gains kind: publisher (the fetched bytes changed) or rendition (only our conversion changed). A removed page stays in Git and leaves search by default; a redirect to a known item adds an alias instead of a copy. <root>/index/items.jsonl is rendered from the registries by the existing --render step and is the one file the Ontology indexes.

### 2.5 Ontology: the decisions

| Decision | Data | Logic | Action | Security |
| --- | --- | --- | --- | --- |
| Publish or roll back a search release | search_release (Ontology-owned): manifest digest, corpus commit, recipe, evaluation by class, parent, status | SQL function release_gate: the candidate's sealed score is not below its parent's in any class and its authority defects are not higher | propose_release, publish_release, rollback_release | role corpus_intake proposes; role corpus_steward publishes and rolls back |
| Withdraw, restore or demote an item | item_ruling (Ontology-owned) referring to source_item (source-owned, from items.jsonl by a records source: engine/specs/ont/index.md R14) | SQL function withdrawn_items, read by the release build | withdraw_item, restore_item, with criteria (the item exists; no open ruling of the same kind) | corpus_steward; purge of public history is not an action here: it needs the owner's word in the work domain and is done by hand |
| Record that a passage decided something | citation (Ontology-owned): the pinned form, the digest of the quoted lines, the citing file and commit, the last resolve result | tools/cite.py (a program function, read-only) | record_citation, recheck_citation | corpus_intake |
| Admit a source version | none new: the merge of the refresh pull request is the act (GitHub owns refs and checks) | the corpus's ./check | — | the repository's ruleset and review |

Security, stated as it is: inside one OS account a role is a claim the engine checks against roles.json, a guard against error and not a boundary (engine-map, engine-security). The boundary between the public corpus and protected data is custody: the corpus domain is its own store file, holds public text and decisions only, and no Academy path, store or credential is read by any tool of this design; a release holds corpus text only. A real second identity for criterion 1's denied actor comes from agent-identity-scoping; until it is delivered the denial test is the engine's refusal by role and is reported as that.

Schema change: the corpus domain is new (no existing head is touched). It is written with the skill ontology-engineering, shown to the user in its proposal form, planned with ont schema plan and installed from a merged commit after the user's typed acceptance. The sketch docs/designs/corpus-lifecycle-improvement/e4_ont/corpus_eval.schema.json proves the engine accepts the shape; it is not the proposal.

Findings, not built around (to ontology-engineering-capability and postgresql-ontology-migration, with the evidence above): no vector property or nearest-neighbour read; aggregate and around refuse past 10,000 heads of a type; no per-object or per-property read policy and no identity below the OS account; a criterion cannot read through two references; no way to state "exactly one object in this state". Until they are answered, chunks are not Ontology objects here, and "the one published release" is held by publish_release naming the release it replaces.

### 2.6 Evaluation

The gate of a release is a frozen, stratified set: at least 120 rows across documentation, writing, transcript; across tasks (first proof, conflict, stale or superseded, exact identifier, slide-dependent); a public development part in the repository and a sealed part outside it and outside every implementer's view. The harness (corpus-retrieval's) gains an authority count: a documentation question whose first transcript outranks its first documentation hit is a defect. Thresholds are set after the first run on the frozen set and before any candidate is compared; none is set here. Korean is judged by a drill, not by the offline harness: an agent asked in Korean must reach the deciding English passage by its own reformulation; the drill's tasks are part of the sealed set.

### 2.7 Rejected, and non-goals

- Cloud SQL for the corpus: the user's rule and the tariff; nothing measured needs it.
- A vector database service, or PostgreSQL as the served store: one more thing to run for 58k rows; exact scan is 0.6 s and the lexical side needs no vectors. PostgreSQL stays an import target.
- multilingual-e5-small as the offline embedder: measured, no gain over BM25 and 4 of 25 in Korean.
- Evidence spans or chunks as Ontology-owned objects: six times over the engine's read bound, and a write-through of text Palantir's validation page warns against.
- A second search tool or index builder: tools/find.py and tools/build_embeddings.py stay the one implementation; this design adds a module they call.
- Non-goals: what the corpus holds; ranking, context prefixes and the index build's batch (corpus-retrieval); the operational database and its cutover (postgresql-ontology-migration); credit ledgers and runner caps (credit-pool-use); OS identities (agent-identity-scoping).

## 3. Invariants

1. A semantic row is returned only when the file it was built from is the file now in the working copy. Check: a test revises a fixture copy without rebuilding and asserts the row is dropped and counted (the fixture of out/e7, T1).
2. A build never changes a served release. Check: a test fails an embed call mid-build and asserts current.json and the served directory's digests are unchanged (T3).
3. The same inputs give the same release id; publishing it twice changes nothing. Check: a test builds twice and compares ids; a second switch is a no-op.
4. A withdrawn path is in no answer of a release issued after its ruling, on any host that installed it; a replica whose not_after has passed refuses, and a pointer without one never does. Check: a test reissues with one withdrawn path and asserts no lexical or semantic hit of it; a test sets a pointer's not_after in the past and asserts exit 4, and a pointer with null and a clock ten years on asserts exit 0.
5. A pinned citation resolves to the bytes it was pinned on, or says why not. Check: tests over a fixture history (exact, moved, changed, unresolved); a run over the platform repositories reports counts.
6. The default call opens no socket and reads no credential (corpus-retrieval's invariant, kept). Check: its test with the network namespace closed runs with a release installed.
7. A manifest names its index files relative to its own directory and its withdrawn paths relative to the corpus root, and neither leaves its tree. Check: release verify refuses an absolute path and a path with a .. component in either place.
8. Every Ontology action of the corpus domain is refused for a caller whose role does not hold it, and every refusal is logged. Check: ont scenario over the proposal's schema, the cases of out/e4.

Crash walk, publish (attempt before effect; the real target decides):
- a. propose_release records the candidate with its manifest digest. Crash after a: a candidate exists, the pointer is old; nothing is served from it; repeat from b.
- b. the release directory is verified against the manifest (read only). Crash after b: as after a.
- c. current.json is renamed into place. Crash after c: the host serves the candidate while the store says candidate; release reconcile reads current.json and the manifest digest and applies publish_release with the same request id (already_applied on a second run).
- d. publish_release records the outcome and marks the replaced release superseded. Crash after d: done.
Rollback is the same walk with the parent. Withdrawal: withdraw_item, then a reissue (a new manifest over the same files), then the publish walk; a crash between the ruling and the reissue leaves the ruling open and the item still served, which release status shows as "ruling not in the served release".

## 4. Pull requests in order

Wave 1, lifecycle-corpus, files and Git only (no store, no spend):
1. cl-cite-pin (contract, python, about 350 lines): tools/cite.py with pin, resolve and check; its tests; the requirement in specs/corpus.md. Usable: any design can pin and any reviewer can resolve offline.
2. cl-release-manifest (contract, python, about 450 lines): tools/release.py (build, verify, switch, rollback, reissue, status); its tests; the requirements in specs/corpus.md. Usable: the installed index becomes release 1 with a manifest.
3. cl-release-read (contract, python, about 350 lines, after 2): the reader's rules of section 2.2 at the places where tools/find.py admits and prints hits; tools/build_embeddings.py refusing a served index and starting a new one from a copy; tests from the fixtures of out/e7. Usable: stale and withdrawn hits stop; an expired replica refuses.
4. cl-eval-strata (contract, python and data, about 400 lines): the development gold rows by stratum, the authority count in the harness, the sealed set's format and the command that scores a sealed file kept outside the repository. Usable: a release can be gated.

Wave 2, after wave 1 has merged and is installed:
5. cl-identity (contract, python, about 500): item, aliases, publisher_state, duplicate_of, change kind; the rendered items.jsonl; removed pages out of search; redirects as aliases.
6. cl-ont-schema (contract, schema, lifecycle-platform, about 400): the corpus domain with its proposal, plan and scenarios; installed after the user's typed acceptance.
7. cl-ont-release (contract, python, about 350): release publish, rollback and reissue through the actions with the crash walk above; withdraw and restore; record_citation from cite check.

Wave 3, measured before built:
8. cl-replica (effect): the PC replica installed and verified by release verify, refreshed with the corpus, and one stage on the PC answering from it; a release archived to the Ultra Drive with a restore receipt.
9. cl-offline-embedder (plain, a measurement): a larger open model and the translate-then-search drill on the sealed set, on the PC; the result decides whether a vector file ships in a release at all.
10. cl-talks-provenance (contract, small): palantir/talks/README.md:14 corrected to the three declared transcript sources; the recipe members and checker extended to palantir/talks.
11. cl-pg-import (contract, python, lifecycle-corpus, about 400): tools/release_pg.py imports a release into PostgreSQL + pgvector by its manifest (files, chunks, vectors, the withdrawn list, the release row), then reconciles identity (path, line range and file digest of every chunk; item keys are added once cl-identity has merged), exact top-10 against the SQLite reader with stored chunk vectors as the queries (no query is embedded, so the rehearsal runs offline), recall by class, a second role's denial after a withdrawal, a switch and a rollback, and a dump restored to the same identity digest; the script of out/e8 is its starting point and a local container its test target. It is the one unit outside the wave order: its page is written when cl-release-read has merged and is installed, and it waits for nothing of wave 2.

Small, outside the waves: the shifted citation of docs/designs/sdd-hybrid-lifecycle.md:67 is corrected by cl-cite-pin's first check run as a lane-small unit of lifecycle-platform.

The four pages of wave 1 are in the store. Each page of wave 2 and 3 is written when the wave before it has merged and is installed (cl-pg-import as its own line says); those seven units and the sealed set's step below are deferred by this record.

The sealed set is a step of the Lead, not of a unit, because no implementer may see it: after cl-eval-strata has merged and before its use is recorded, the Lead submits one job of ap-batch-claude (job evals, within its cap) that writes at least 60 rows in the format of cl-eval-strata, by stratum, and 20 drill tasks in Korean and English, from ranges a sampling script chooses; the script, its seed, the job's input and output files and the rows all stay in /var/lib/agent-platform/evals/corpus-sealed/ (root only) and in no repository, and the runner's ledger holds a batch id, counts and a cost, no text (read today: /var/lib/agent-platform/api/claude-ledger.jsonl). The Lead checks the rows with the harness's own row checks and by reading ten, and no row's text enters a page, a design record or the store; their SHA-256 is what a result names. A copy on the Ultra Drive waits for cl-replica, which builds the archive and its restore receipt. With the 60 development rows the frozen set is 120 or more. The step is recorded as a finding of the intent with its command, readback and undo before it is run.

Order inside wave 1: cl-cite-pin, cl-release-manifest, cl-release-read, cl-eval-strata, each depending on the one before, because each adds requirements to specs/corpus.md at the next free numbers and every pull request of that repository rewrites SHA256SUMS, which nothing regenerates at a rebase; should cl-cite-pin stop, the Lead amends that dependency away and rebases by hand. cl-eval-strata comes last because it makes a result name the served release and the index its calls read (its members release and vector_db).

Order against corpus-retrieval: cl-release-read and its cr-find-offline both edit tools/find.py; cl-release-read touches the places where hits are admitted and printed only and is made ready after cr-find-offline when that unit exists in the store, else first; cl-eval-strata edits tools/eval_retrieval.py, which cr-eval-gold made, by adding members and never renaming one. The store's write-set overlap list is read before each ready.

## 5. Undo

Wave 1 is reverted by reverting its pull requests: release 1 holds a copy of today's index, and the file of today stays where it is. A release directory is deleted only when it is neither current nor the parent of current. The corpus domain is undone by not using it: no other domain refers to it. The point after which undo needs a migration: the first pinned citation merged into a design (the form must stay resolvable), and the first withdrawal ruling relied on by a reader.

## 6. Open points only the user can decide

- Typed acceptance of the corpus domain's schema proposal before its install (wave 2).
- Purge of anything from the public history of lifecycle-corpus, should a withdrawal ever need it; and on what basis third parties' copies are kept in a public repository (docs/designs/corpus-lifecycle-improvement/EVAL.md, F12).
- A card-spend cap, only if a job would pass the credit pools: this design needs none.

## 7. Least sure of

- Whether a confined stage can read <releases> (specs/ap/run-limits.md): cl-replica makes it readable there and proves it; until then a stage has no served release and answers lexically from the working copy, as section 2.2 allows.
- Refusing on a replica after its not_after: it is the only way a disconnected copy learns of a withdrawal, and it can stop a reader during an outage; --expired-ok is the escape, 14 days after a sync the default. A reviewer should try to break both.
- Whether items.jsonl as one records source stays under the engine's bounds (50,000 records a run; reads of a type past 10,000 heads): 8,313 files today.
- The moved verdict of resolve when the same lines occur twice in a file.
- The free-trial credit paying Vertex is the user's statement; Google's page says otherwise for accounts opened after 2026-11-16 (out/e6_pricing_research_subagent.md). The first paid job is reconciled against its charge before any sizing.

## 8. Criteria, units and budget

- "Authorized operators govern corpus decisions…": cl-ont-schema, cl-ont-release; the second identity from agent-identity-scoping.
- "New and revised publisher documents…": cl-release-manifest, cl-release-read, cl-identity.
- "A Lead can use the public corpus to judge a real LifeCycle architecture decision…": cl-cite-pin, cl-release-read, cl-replica; finding itself by corpus-retrieval's offline call.
- "Agents receive more useful and correctly attributable context…": cl-eval-strata, cl-offline-embedder; the context batch by corpus-retrieval.
- "The migration Lead can import, reconcile, and rebuild…": cl-pg-import, on the manifest of cl-release-manifest; its first run is the migration Lead's.
- Budget: the intent's constraint formula for batch spend; for units, the host's measure of USD a merged unit at list price as other intents carry it; wave 1 is four units; notify at 100 percent, hold at 150 percent (the numbers are in the intent's notes).
