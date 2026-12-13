# Independent adversarial E2E evaluation of the LifeCycle corpus redesign

Evidence and scripts: eval-fable/ beside this file (out/ holds one JSON per experiment). This file was written by the evaluator session; FABLE-HANDOFF.md, INTERVIEW.md, NEXT-WORK.md and the two JSON files beside it were written by others and were not edited.

Evaluator: Claude Fable 5.2, session 14bf3ab9, 2026-12-12T15:51Z to 18:00Z, with an addendum at 21:45Z (section 13), on the VPS and, by the user's word of 16:21Z, on the local PC (checks account). Intent: corpus-lifecycle-improvement (draft). Installed corpus: /root/workspace/external/reference-docs at 73c3c7c. Everything below is one of three kinds and is marked: [R] reproduced by a run of this session (evidence file named), [D] read in a document or source today (path:line), [H] hypothesis not tested.

Host names, tailnet node names and the PC's account are replaced by placeholders in this record and its outputs (`vps`, `<pc-node>`, `<pc-check-node>`, `<pc-workdir>`).

## 1. Verdict

Do not write the Design/Spec and Plan from the interview's structure as it stands. The direction (stable items, revision-bound citations, releases, Ontology-governed decisions) survives the tests; five of its premises do not:

1. The 2/25 baseline measures the query rule of tools/find.py (Boolean AND), not the corpus structure. BM25 with OR over the same chunks, offline, finds 18/25 (20/25 without transcripts). A redesign justified by 2/25 is justified by the wrong number. [R]
2. "Search in Cloud SQL + pgvector" cannot be the first proof. The first proof is restricted retrieval on the PC; a vector index whose query embedding is bought from Vertex at query time does not answer there (reproduced on the VPS without network and on the PC itself). A local open model answers there with no network (66 ms a query on the VPS), level with BM25 in English on a sub-corpus; on the full corpus (PC, 21:40Z) it is level with BM25 in English and finds 4 of 25 Korean questions at 10: a small local model does not meet the need. See E9, F2 and the addendum. [R]
3. The corpus index does not need Cloud SQL, and by the user's word of 16:18Z Cloud SQL is not used if its minimum alone passes USD 40 a month. The smallest SLA-covered instance costs about USD 52 to 67; the shared-core ones USD 10 and 28 (no SLA). The whole index runs in a local PostgreSQL 17 + pgvector container held to 600 MB. [R for the local run; prices quoted, section 7]
4. The host's Ontology engine carries the decisions (admit, publish, supersede, withdraw, restore, release) with refusals, idempotent retries and an audit log, but not the high-volume rows and not the security: a type with more than 10,000 objects refuses aggregate and around; a role is a self-reported claim inside one OS account. "The entire corpus operated through the Ontology" is reachable for decisions now and for chunks and access control only with engine work that is not in any plan. [R]
5. Publisher/Feed → SourceItem → SourceRevision → EvidenceSpan misses two distinctions the data already forces: a publisher's change versus a change of our own converter (334 of the 377 recorded "changes" are the latter), and one work published at two URLs. [R]

What should change before Design/Spec and Plan is section 8; the order of work is section 9.

## 2. State verified at the start

- ap status --sql-brief and ap status corpus-lifecycle-improvement at 15:52Z: the intent is draft, not confirmed, no units, five open criteria; the ten interview answers are stored as accepted defaults (questions 1 to 10, rounds 1 and 2); three requests routed (order act-rq-e108cba6, decisions act-rq-f7b8ce0d and act-rq-f473d115), all words_verified false. [R]
- corpus-retrieval: confirmed by delegation; cr-eval-gold (PR 88) and cr-transcript-check (PR 89) merged and owing use; its design already plans cr-find-offline (BM25 with OR) and a context batch (../ws-corpus-retrieval/DESIGN-corpus-retrieval.md:6-8, section 10). [D]
- postgresql-ontology-migration: confirmed by the user 15:07Z; no units; its round-3 answer 10 gives this evaluator the scope, verdict and the decision to proceed or revise. [R]
- ./check on the installed checkout: check: ok in 4 min 56 s. The lexical baseline reproduces exactly (2/25, 7 unsearched), on the VPS and from a fresh clone of 73c3c7c on the PC (same result digest 63ea94c5…, 10,654 checksums pass there). [R] out/e1_*, section 5 E9
- Words of the user during this session, routed to the intent: act-rq-17555e6d (Cloud SQL API), act-rq-fd721c85 (20 TiB Drive of the AI Ultra account; no Cloud SQL if its minimum alone passes USD 40; try locally), act-rq-52c74587 (check the PC's resources and use them fully).
- Correction of a reading of this session: at 16:12Z gcloud answered that the Cloud SQL Admin API was not enabled on the active project; the audit log shows it enabled at 16:14:03Z from a browser; at 16:17Z sqladmin and sql-component are enabled and the project has 0 instances. [R]

## 3. What "operated through an Ontology" means here (Palantir, documentation class)

- The Ontology represents decisions, not simply data, for humans and agents: palantir/docs/foundry/architecture-center/ontology-system.md:13. Decisions are modelled by the four-fold integration of data, logic, action and security: :25; nouns need verbs: :31; logic powers actions: :33; security is granular per data, action and function, inherited by agents from a user or a project, reconciled at the time of interaction: :49-51. It is not a semantic layer: :57.
- An Ontology is not a raw write-through of source systems; it is validated by tasks, with people and agents, without purpose-built crutches: palantir/docs/foundry/ontology/ontology-design-validation.md:15-19.
- An object type is a real-world entity or event: palantir/docs/foundry/ontology/core-concepts.md:41.
- Text for retrieval: chunks are Ontology objects linked back to the original object (palantir/docs/foundry/ontology/document-processing.md:35); embeddings are a vector property of an object type (palantir/docs/foundry/ontology/using-palantir-provided-models-to-create-a-semantic-search-workflow.md:19, :37); when the whole context fits, start without search (palantir/docs/foundry/ontology/ontology-augmented-generation.md:13).
- Security: object and property policies give row, column and cell-level reads, enforced at read time only, and do not extend to downstream outputs or exports; pair them with a marking (palantir/docs/foundry/object-permissioning/object-security-policies.md:11-18). A restricted-view policy does not extend to functions, actions, OSDK responses or exports (palantir/docs/foundry/security/restricted-views.md:15).
- Actions: submission criteria decide whether an action can be submitted (palantir/docs/foundry/action-types/submission-criteria.md:15-17); the action log captures decisions as data: who decided what, when, in what context (palantir/docs/foundry/action-types/action-log.md:11-14, :28). Schema changes are reviewed as proposals before main (palantir/docs/foundry/ontologies/review-ontology-proposals.md:11).

Reading for the corpus: the decisions are admit a source, accept a revision, publish or roll back a search release, withdraw and restore an item, rule on a conflict, cite a passage. Those are the objects and actions that must exist. Chunks with a vector property are legitimate Ontology objects in Palantir; whether this host's engine can hold them is a separate question (F7). An offline replica is an export in Palantir's terms: no read policy follows it, so something marking-like must (F4).

## 4. Method

Task-based validation (ontology-design-validation.md:15-19): the questions are what a Lead and a network-limited agent must do, run through the normal entry points, with faults injected. Fixtures and counterexamples are the evaluator's. Boundaries kept: no paid call (no Vertex request, so no hybrid score of this session), no write to the installed corpus, the installed index or an installed store other than routing this session's four requests, no private data, no cloud resource created. Local disposable resources were created and removed (section 11).

## 5. What was run and what it showed

| Id | Entry point and fixture | Result | Evidence |
| --- | --- | --- | --- |
| E0 | ./check; tools/eval_retrieval.py --mode lexical | check: ok; 2/25 at 10, 7 unsearched, identical to the baseline file | baseline-lexical-20261212.json |
| E1 | BM25 (OR) over the 58,061 chunks tools/build_embeddings.py makes, gold set, the harness's own hit rule, offline | hit at 10: 18/25 all classes, 20/25 without transcripts; at 5: 16/25; one query 28 ms. With transcripts in, 3 (plain) to 6 (stemmed) of 25 documentation or blog questions have a transcript in the top 5. Transcript rows: 0 to 1 of 7. Korean without Latin terms: 0/8 (no searchable token); Korean keeping English terms: 5/8. Same scores with the network namespace closed | out/e1_bm25_decompose.json, .offline.json |
| E2a | Manifests, git history, front matter | Palantir: 383 copies carry former paths, 9 same_as, 62 searched copies without a copy date; talks declare 31 asr, 58 youtube-captions, 46 gemini-video (README line 14 says all gemini-video), writer_model unknown for 42; YouTube: 876 automatic captions, 3 gemini-vertex, no prior revision kept; 857 of 2,342 Palantir routes carry no basis sha256 | out/e2a_identity_audit.json |
| E2b | Every corpus citation path:a-b in origin/main of the six platform repositories, dated by git blame, compared with the corpus commit of that date | 372 citations (138 distinct ranges): 371 hold the same text today, 1 silently shifted (lifecycle-platform docs/designs/sdd-hybrid-lifecycle.md:67 cites action-log.md:30; the sentence is now at :28) | out/e2b_citation_drift.json, .rows.jsonl |
| E2c | The one real refresh (377 changed Palantir copies, 2026-12-05), old copies from palantir/raw/superseded | 97.9% of the old lines no longer hold the same text at the same line number; 334 of the 377 are API pages rewritten by the converter (JSON body moved to raw/api-json), not by the publisher; all 377 old revisions are recoverable (git and raw/superseded, sha verified); 23.7% of the re-embedded chunks had unchanged text | out/e2c_revision_impact.json |
| E3 | Read-only audit of /var/lib/agent-platform/corpus-vectors.sqlite | 8,305 files, 57,921 chunks, no orphan, no bad range; 8 AI Engineer transcripts unindexed (as INDEX-GAP-20261212.json); meta holds model, dim, dtype only: no corpus commit, chunker or prefix recipe, build id or manifest digest; chunk ids are autoincrement; 59 groups (122 chunks) of byte-identical embeddings under two paths (palantir/writing/blog and palantir/writing/site mirrors); github/ (43 md), philschmid/, official/ are in no index | out/e3_vector_index_audit.json |
| E4 | Candidate corpus schema on a throwaway ont --sql-store: ont schema check, action apply/validate/batch, search, aggregate, around, fn, log | Reproduced: authorized promotion; denied actors (not_granted, role_not_admitted); retry with the same request id (already_applied), with other parameters (request_id_reused); stale write (revision_conflict); criteria (item_withdrawn, no_eval); withdraw and restore change what a servable SQL function answers at once; the superseded revision stays readable; refusals are logged. Limits: the actor is logged actor_trust self_reported; a caller that claims no role reads every type; at 12,000 objects aggregate and around refuse result_too_large (10,000 heads); a criterion cannot read through two references ($revision.item.status is unknown_property) | e4_ont/corpus_eval.schema.json, e4_ont/run_e4.py, out/e4_ont_scenarios.json |
| E5 | unshare -n on the VPS; the PC itself | Lexical find answers with no network; --hybrid fails (no ADC token); on the PC there is no gcloud at all | section 5 E9, transcript of this session |
| E6 | Cost model from measured sizes and a price table that is an input | Section 7 | e6_cost_model.py, prices.json, out/e6_cost_model.json, out/e6_pricing_research_subagent.md |
| E7 | The interview's E2E case through the current tools on fixtures (find.main with an injected embedder, build_embeddings.main with a failing embedder, refresh diff) | T1 a revised page with an index not rebuilt: the same range is returned, the text under it is different, no warning. T2 withdrawal: the primary stops returning the page once its file is deleted; a replica copied before still returns it and has nothing to refuse on. T3 a failure in the second wave: the serving file is left with the withdrawal applied, 199 of 250 new pages, equal to neither the previous nor the target release; the retry converges with no duplicate; 29 texts paid twice. T4 a page moved to a new URL: the new URL is "new", the old "removed" and its copy kept and still searched (specs/refresh.md R13) | e7_current_tools_e2e.py, out/e7_current_tools_e2e.json |
| E8 | The installed index loaded read-only into PostgreSQL 17.12 + pgvector 1.0.0 (local container, loopback) | 57,921 of 57,921 rows, identity sets equal; exact top-10 equal to the SQLite backend for 22 of 25 queries (mean overlap 9.96 of 10: ties); scan 1,953 ms in SQLite, 569 ms exact in PostgreSQL (docker exec included), HNSW 2.6 ms server-side with recall at 10 of 0.998; with a class filter recall falls to 0.88 (documentation only) and 0.79 (talk transcripts only; 0.88 with iterative scan). Row-level security: after withdraw, the retrieval role sees 0 rows of the item in a count and in a nearest-neighbour query, the owner still has them; every write by that role is refused. Publish of a candidate release and rollback are one transaction each; rollback restores exactly. Held to 600 MB: no OOM, HNSW query 4 ms, reindex 207 s. pg_dump 383 MB (two releases), restore gives the same identity digest | e8_pgvector_parallel.py, out/e8_pgvector_parallel.json, out/e8b_pg_small_memory_and_restore.json |
| E9 | A fresh clone at 73c3c7c on the PC (22 logical CPUs, no GPU, load 14 to 32 from other units); an open multilingual embedding model on CPU, then on the VPS; gold set, 25 Korean translations, ten first-proof questions | Full corpus on the PC: clone at 73c3c7c passes all 10,654 checksums and gives the identical lexical result (digest 63ea94c5…); --hybrid fails there (no gcloud). The embedding run (intfloat/multilingual-e5-small, CPU, nice) reached 47,424 of 58,061 chunks at 17:29Z; at about 17:30Z the whole PC left the tailnet (<pc-node>, <pc-wsl-node>, <pc-stage-node>, <pc-check-node> offline); the run was resumed at 21:29Z from its marker and scored at 21:40Z: the full-corpus result is in the addendum (section 13) and replaces the sub-corpus reading that follows. Same experiment on the VPS on a declared sub-corpus (13 path prefixes, 2,307 chunks, 4% of the corpus; hit rates are optimistic against the full corpus), hit at 3/5/10: English gold 25 rows: BM25 17/20/20, local semantic 18/20/21, RRF hybrid 18/19/21. Korean without Latin terms, 25 rows: BM25 0/0/0, local semantic 6/7/11. Ten first-proof questions: BM25 5/6/6, semantic 1/1/5, hybrid 3/6/9; in Korean 1/1/3. Embedding 2,307 chunks took 299 s on 2 cores; one query (embed and scan) 66 ms, no network | e9_pc_local_semantic.py, fixtures/, out/e9_vps_subcorpus_local_semantic.json |

## 6. Findings

Severity is the evaluator's: blocking = the Design/Spec would be wrong without it; high = a criterion of the intent cannot be met; medium = costs rework or hides a failure.

F1 blocking. The baseline is not a baseline of the corpus. find.py requires every word within 3 lines (tools/find.py docstring, "Every word must occur within WINDOW lines"); the harness passes every non-stop word of a paraphrased question. E1 shows the same chunks answer 18 to 20 of 25 with OR ranking, offline, in 28 ms. Change: no acceptance threshold and no design decision of this intent may be measured against 2/25. Baseline again after corpus-retrieval's cr-find-offline, on the frozen set, per class.

F2 blocking. Restricted retrieval and Korean. Semantic search today needs Vertex at query time; the PC has no gcloud; a stage has no network. A question in Korean with no Latin term has no lexical token at all (0/8). So the first proof (interview answer 1) cannot be met by gemini-embedding-001 vectors in any store. E9 measures the alternative on a sub-corpus: a 118 M-parameter open model on CPU equals BM25 in English, and fused with BM25 it finds 9 of 10 first-proof questions against 6 for BM25 alone; for Korean it finds 11 of 25 at 10 and 7 at 5, on a pool 25 times smaller than the corpus. The full-corpus run (section 13) removes the optimism of the sub-corpus: English is level with BM25 (hit at 10: 17 semantic, 18 hybrid, 20 BM25 without transcripts), Korean is 4 of 25 at 10, and on the first-proof questions fusion with this model is worse than BM25 alone (3 against 5 of 10). So a small local model makes semantic search available offline but meets neither the Korean requirement nor a gain over BM25. Change: the Design names the query embedder that runs where the reader runs and treats a cloud-only embedder as an online extra; for Korean it compares, on the sealed set, a larger local model against the reader translating its own question into the publisher's terms before the call (Korean keeping English terms already scores 5/8 lexically, E1). The index build belongs on the PC (the VPS embeds 8 chunks a second), and the PC was unavailable during this very run: a release must be buildable in pieces and resumable, and serving must not depend on the builder.

F3 high. Security is not carried by the engine. The engine map says so (within one OS uid a role is a claim; reads take no role; grants name object types, not properties) and E4 reproduces it. Palantir's security is granular and evaluated at interaction (ontology-system.md:49-51; object-security-policies.md:11-18). E8 shows where a real boundary can sit: a database role with row-level security, a different credential per role. Change: the public/protected boundary is enforced by separate stores and credentials (the corpus never shares a database, a role or a snapshot with Academy data); Ontology grants are the guard against error on top. Criterion 1's "denied actor" must be a caller under another OS or database identity, not another claimed role. Depends on agent-identity-scoping (five draft units).

F4 high. There is no release. The index is one file mutated in place, deletions first (tools/build_embeddings.py main), with no corpus commit and no recipe in its meta. T1, T2 and T3 follow from that. Change: the unit of publication is an immutable release manifest (corpus commit, per-file sha256, chunker, context and embedding recipe with model and dimension, eval result, parent release); a build writes beside the served release and is switched in by one action; a reader refuses a hit whose file sha differs from the manifest's; a replica carries the manifest, a not-after time and the list of withdrawn items as of its build, and refuses to answer past not-after. Withdrawal offline is therefore bounded staleness, not immediacy: the Design must state the bound, since no policy follows an export (object-security-policies.md:17-19).

F5 high. Identity. (a) The key is the URL: a moved page becomes a second item and the first stays served (T4, specs/refresh.md R13). (b) "Removed by the publisher" has no status: the copy is kept and searched as current documentation. (c) One work at two URLs is served twice (59 groups). (d) A revision record does not say who changed: 334 of 377 changes are our converter's. Change: three levels instead of one: source version (digest of the bytes the publisher served, with URL and fetch time), rendition (converter or transcriber recipe and the digest of its output), and the item they belong to (publisher's native id where one exists: video id, post id; else first-seen canonical URL plus an alias table fed by redirects). Supersession and conflict are stated between source versions only; a rendition change never alerts as a publisher change. Add work-level duplicate links (same_as exists for 9 copies only).

F6 medium. Historical citations: the risk is real and the remedy is cheap. Today 371 of 372 citations still name their text; one refresh moved the text under 97.9% of the lines of the files it changed, and one citation already points at the wrong sentence with nothing to catch it. Every old revision is in git. Change: a citation is path:a-b@<sha12 of the rendition> (or @<corpus commit>); a resolver answers exact, moved (with the new range) or unresolved from git, with no database; a check over the platform repositories runs it. Materialize as objects only the cited spans (138 distinct today) with the digest of their quote, not every span of the corpus. 857 routes without a basis sha get one.

F7 high. What the engine cannot hold. Chunks as Ontology-owned objects pass the read bound six times over (57,921 against 10,000), there is no vector type and no nearest-neighbour read, and items alone (8,313 files) are within one refresh of the bound. Palantir holds chunks as objects with a vector property (section 3); here that is absent in the engine, and by the skill's rule that is a finding, not a schema workaround. What works today: decisions as Ontology-owned objects and actions (E4), and high-volume rows read through SQL functions (the servable function answered in 10 ms with 12,000 revisions). Change: first-wave Ontology scope = item, source version, release, citation, conflict, review decision, with their actions; chunks and embeddings stay derived rows of a release, exposed by functions; the engine gaps (paged aggregate over large types, vector property and search, per-object policy, a criterion over two references, a singleton for "the served release") go to ontology-engineering-capability and postgresql-ontology-migration as findings with this evidence.

F8 high. Cost premises. Section 7. Three need the owner: the free-trial credit and Vertex, the price of the Flash models from January, and the Cloud SQL floor.

F9 medium. A class filter breaks approximate search: recall 0.88 and 0.79 at default settings. "Documentation decides" is a class filter. Change: at this size use exact scan (0.6 s for 58k to 116k rows in the container; HNSW is not needed), or one index per class; gate a build on recall per class, not overall.

F10 high for the acceptance design. The evaluation set cannot carry thresholds: 32 rows, 25 scored, 10 of 16 documentation rows about Automate, none about the first proof, none in Korean, transcripts scored apart on 7 rows, and the set is committed in a public repository, so nothing is held out (postgresql-ontology-migration answer 9 requires held-out Korean and English tasks). At n = 25 a score of 72% has a 95% interval of about ±18 points. Change: before thresholds, a stratified set of at least 120 rows by class and by task (first proof, conflict, stale, withdrawn, exact identifier, slide-dependent), Korean pairs, a sealed part kept outside every implementer's worktree and outside the public repository, and a score for authority (a transcript above documentation for a documentation question is a defect). fixtures/ holds 10 first-proof questions and 25 Korean translations as a start; they are the evaluator's, unsealed.

F11 medium. Evidence quality is declared, not checked. palantir/talks/README.md:14 contradicts the files' own declarations; the transcript checker covers youtube/ only and passes with 0 transcripts under the recipe (876 captions, 3 legacy); conflicts are 35 hand-kept records, so a newer talk that contradicts documentation is surfaced only if someone wrote the record. [H] automatic claim and conflict candidates are untested.

F12 medium, for the owner. lifecycle-corpus is a public GitHub repository with no license that holds full copies of publishers' pages and 879 transcripts of third parties' videos. An Ontology withdrawal stops serving; it does not take anything out of a public history or its forks. The Design must name two acts: withdraw (status, automatic propagation) and purge (history, the owner's word), and state per publisher on what basis copies are kept. This is a custody question, not a legal opinion.

F13 medium. Coverage. docs/ and youtube/ are unreachable offline today; github/, philschmid/ and official/ by no search; 8 installed transcripts are unindexed and 5 videos wait in draft PR 90 (checks green).

F14 blocking for the Plan. Sequence. Section 9.

F15 note. The portable artifact is readable everywhere today: the stock Python of both hosts has SQLite with FTS5 (VPS 3.45.1, PC 3.46.1), so a lexical index in one SQLite file needs no install on either. [R]

## 7. Cost under the monthly credit

Measured: 8,313 files, 58,061 chunks, about 20.1 M tokens of chunk text, 18.6 M of document text (chars/4, the tools' own estimate). Prices are quotes fetched 2026-12-12 by a web subagent (out/e6_pricing_research_subagent.md); the free-trial and developer-credit sentences were fetched a second time; the Cloud SQL figures and the discount-exclusions page were not. Every figure is to be reconciled against a real charge before sizing.

| Item | Figure | Note |
| --- | --- | --- |
| Monthly credit (AI Ultra 5x, developer program) | USD 40 a month, each grant valid one year | store pool gcp-gdp-monthly KRW 53,743 |
| Free-trial USD 300 | Google's page: cannot pay for Gemini platform (Vertex AI) services for sign-ups or upgrades on or after 2026-11-16; valid 90 days; Cloud SQL not excluded | the store routes pool gcp-free-trial (expires 2027-03-09) to provider gcp-vertex-ai, and the user's decision "Vertex promotion lasts until March" (../ws-credit-pool-use/DESIGN-credit-pool-use.md:14) rests on it. Unreconciled: no billing export, no ledger. If the page applies, Batch beyond USD 40 a month is card spend |
| Embedding, full build | USD 3.01 online, 2.41 batch | the Vertex list shows a 20% batch discount for gemini-embedding-001, not 50% |
| Context prefix for every chunk, whole document as context | USD 203 (3.5 Flash-Lite batch) to 999 (3.8 Flash batch at the January price) | one file (release-notes/2026.md, 1,520 chunks) is 443 M input tokens of it |
| Same, context window 8k / 2k tokens | USD 52 / 29 (Flash-Lite) | or 51 with whole documents if implicit cache hits reach 90%, which batch does not promise |
| 879 YouTube videos re-made from video (327 hours) | USD 24 (Flash-Lite) to 107 (3.8 Flash from January) | 3.8 Flash promotional price ends 2026-12-31 |
| Steady state (3,000 chunks and 40 video-hours a month, assumed) | about USD 0.1 + 2.7 + 13 | the assumption is the evaluator's |
| Cloud SQL, 10 GiB, us-central1 | USD 10 (db-f1-micro) and 28 (db-g1-small), shared core, outside the SLA; USD 52 for 1 vCPU and 3.75 GiB; USD 67 in Seoul | the user's word of 16:18Z: not used if the minimum alone passes USD 40. The SLA-covered minimum does; the shared-core ones do not |
| Local PostgreSQL + pgvector | USD 0; 147 MiB resident under a 600 MiB cap; 127 MB table + 113 MB index per release | E8 |
| Drive (20 TiB of the AI Ultra account) | provider reading 16:51Z: 20 TiB total, 19.906 TiB free; a release dump is 0.2 to 0.4 GB | room for every release ever built; upload and restore not exercised here |

Reading: under USD 40 a month the corpus work fits only with a bounded context window and Flash-Lite; a dedicated Cloud SQL instance alone takes the whole credit and more; the embedding itself is noise. The spend rule of the intent (measured eligible units times a verified tariff) cannot be evaluated yet because no tariff has been verified against a charge.

## 8. What should change before Design/Spec and Plan

1. Replace the baseline and the gate (F1, F10): frozen stratified set with a sealed part, scored per class and per language, with authority and citation validity, on the offline call first.
2. Make the offline artifact the served one (F2, F4): the release is a portable file set (text at a corpus commit, a lexical index, vectors from an embedder that runs offline, the manifest). Every host serves from a verified copy of it. A PostgreSQL copy, if any, is derived from the same manifest and is an online convenience. This inverts interview answer 10's "search in Cloud SQL + pgvector".
3. Decouple the corpus from the operational cutover (criterion 5 already asks for independence): no corpus criterion waits on Cloud SQL; postgresql-ontology-migration takes the corpus index out of its first-wave cutover scope or states why a local PostgreSQL does not serve.
4. Restate the hierarchy (F5): Publisher/Feed → Item (with aliases and duplicate links) → Source version → Rendition → span as an address (rendition digest + range), with Citation as the stored object. Evidence spans are computed, not stored.
5. Scope the Ontology to decisions (F7) and name the engine gaps as findings for their owners; write the corpus schema from e4_ont/corpus_eval.schema.json as a starting sketch, not a proposal: it has not been through the proposal form or a plan review.
6. Put the security boundary where it can be enforced (F3) and define withdraw versus purge and the replica's staleness bound (F4, F12).
7. Reconcile the credit facts with one real charge before any sizing (F8); record the user's Cloud SQL rule as a constraint of both intents.
8. Correct what is simply wrong today, as small units of their owners: palantir/talks/README.md:14; the 8 unindexed transcripts; a basis sha on every route; the stale citation in docs/designs/sdd-hybrid-lifecycle.md:67.

## 9. Order of work proposed

1. corpus-retrieval: cr-find-offline measured on the frozen set (E1 says what to expect); the set extended and sealed (F10).
2. This intent, on Git and files only: the manifest and the release switch for the existing index; the sha check at read time; path:a-b@sha citations with the resolver and the check over the platform repositories. No database.
3. This intent: decide the offline embedder and the Korean path on the sealed set and on the full corpus (section 13 rules out multilingual-e5-small alone), then one pilot build of 1,000 chunks with a bounded context window, reconciled against a charge; only then the full build.
4. This intent with ontology-engineering-capability: the decision schema (items, source versions, releases, citations, conflicts) in the existing engine, validated by a drill of real Lead questions with people and agents (ontology-design-validation.md:15-19).
5. Identity and intake: aliases, source version versus rendition, removed and duplicate states in tools/refresh; the transcript recipe for palantir/talks.
6. postgresql-ontology-migration: whatever store it chooses, it imports a release by its manifest and must reproduce E8's reconciliation (identity sets, exact top-10, per-class recall, role denial, rollback).

## 10. Not verified

- A larger local embedding model, and query translation by the reader, on the full corpus (section 13 measured only multilingual-e5-small). Why the PC went offline at 17:30Z: not determined; at 21:28Z the distribution <pc-check-node> reported an uptime of 3 h 57 min, so it started again at about 17:31Z; this run had added 16 threads at nice 5 to a machine already at load 14 to 32.
- Hybrid or Vertex-embedding scores on the frozen set: not run (no paid evaluation before a cap). Command for the owner of that decision: python3 -I -B tools/eval_retrieval.py --mode hybrid.
- Answer quality (faithfulness of an agent's answer), agent-run drills, people in the loop: not run. Everything here scores retrieval and mechanics.
- The effect of a context prefix or generated questions on any score: not run.
- Behaviour of append-only files across refreshes (release-notes/2026.md has one commit so far). [H] every refresh shifts all 1,520 chunk positions.
- Actual credit application to Vertex batch, Cloud SQL prices in the console, the discount-exclusions page, pgvector 0.8.5 on Cloud SQL against the 1.0.0 tested here.
- The PC as a stage sees it (bwrap view), Drive archive and restore, cross-host latency to any cloud region.
- Retrieved text that tries to instruct the reader (injection): not tested.
- Rights to keep and republish each publisher's text.

## 11. What this evaluation created, changed and removed

- Store: four route_request actions (this session's four requests to this intent). Nothing else written.
- This directory: eval-fable/ (scripts, fixtures, out/). The other files here were not edited.
- VPS: a throwaway ont store, a pgvector container with its image, and a Python environment for E9 under the session scratchpad, all removed; free disk as before (24 to 25 GiB).
- PC, its check account: <pc-workdir>/fable-corpus-eval (uv, a Python 3.12 venv with torch CPU, the model cache, a clone of the public corpus, the embedding matrix; about 2.3 GB; 1.7 GB measured at 16:24Z before the model and the matrix). Run under nice 19. Left in place for the next Lead; remove with rm -rf of that one directory. Nothing outside it was written.
- Google Cloud: reads only (services list, sql instances list, one audit-log read). No API enabled by this session, no resource created.
- Web: public pricing pages fetched by two subagents, no account or project data sent.

## 12. Reproduce

    cd /root/workspace/work/ws-corpus-lifecycle-improvement/eval-fable
    C=/root/workspace/external/reference-docs
    python3 -I -B e1_bm25_decompose.py $C out/e1_bm25_decompose.json
    python3 -I -B e2a_identity_audit.py $C out/e2a_identity_audit.json
    python3 -I -B e2b_citation_drift.py $C out/e2b_citation_drift.json /root/workspace/platforms/*/
    python3 -I -B e2c_revision_impact.py $C out/e2c_revision_impact.json
    python3 -I -B e3_vector_index_audit.py $C /var/lib/agent-platform/corpus-vectors.sqlite out/e3_vector_index_audit.json
    (cd e4_ont && python3 -I -B run_e4.py <new empty scratch dir path> ../out/e4_ont_scenarios.json 12000)
    python3 -I -B e6_cost_model.py $C prices.json out/e6_cost_model.json
    python3 -I -B e7_current_tools_e2e.py $C out/e7_current_tools_e2e.json
    # E8 needs a local container: docker run -d --name X -e POSTGRES_PASSWORD=... -p 127.0.0.1:55432:5432 pgvector/pgvector:pg17
    python3 -I -B e8_pgvector_parallel.py $C /var/lib/agent-platform/corpus-vectors.sqlite X out/e8_pgvector_parallel.json
    # E9 on a host with torch and sentence-transformers:
    python e9_pc_local_semantic.py embed <corpus> <workdir>; python e9_pc_local_semantic.py eval <corpus> <workdir> fixtures out/e9_pc_local_semantic.json
    # resume the full-corpus run on the PC (<user>@<pc-check-node>), then score it:
    #   cd <pc-workdir>/fable-corpus-eval && export HF_HOME=$PWD/.hf E9_THREADS=16 E9_MAXLEN=256 TOKENIZERS_PARALLELISM=false
    #   (e9_pc_local_semantic.py loads intfloat/multilingual-e5-small with sentence-transformers: its first run downloads the model from the HuggingFace Hub into $HF_HOME; set HF_HUB_OFFLINE=1 for every later run. "No network" in E9 means at query time.)
    #   nice -n 5 venv/bin/python eval/e9_pc_local_semantic.py embed $PWD/corpus $PWD/work    (continues from work/emb-multilingual-e5-small.done)
    #   nice -n 5 venv/bin/python eval/e9_pc_local_semantic.py eval $PWD/corpus $PWD/work $PWD/eval/fixtures work/e9_pc_local_semantic.json
    #   (copy eval/e9_pc_local_semantic.py from this directory first: the copy on the PC predates the E9_SUBSET option, which the full run does not use)

Fixture-driven scripts (E4, E7, E8) are the evaluator's reading of the proposed contract; a different reading of an ambiguous rule gives a different fixture, which is itself the finding (F5).

## 13. Addendum, 2026-12-12T21:45Z: E9 on the full corpus (PC)

Asked by the orchestrator hws-orch under the user's delegation (request act-rq-6cd824be, after act-rq-29609c29 answer 3). The PC answered again at 21:28Z (load 0.15); the embedding run was resumed from chunk 47,424 at nice 5 with 16 threads and ended at 21:38Z (the last 10,637 chunks in 565 s, about 19 a second on the idle machine against 12 under load); the scoring ran on the PC at 21:40Z. Evidence: eval-fable/out/e9_pc_local_semantic.json (sha256 99ef2a2a73eaca82…, equal on the PC and here). Model intfloat/multilingual-e5-small, 384 dimensions, CPU; 58,061 chunks of corpus commit 73c3c7c; inputs cut at 256 tokens (the 16,704 shortest chunks were embedded with a 512-token limit, which does not cut them). Hit rule and rank cut as tools/eval_retrieval.py; cells are rows hit at 3/5/10, higher is better. [R]

| Question set | Rows | BM25 (OR, stemmed) | Local semantic | RRF hybrid |
| --- | --- | --- | --- | --- |
| Gold documentation and blog, English, all classes searched | 25 | 14/16/18 | 13/16/17 | 16/17/18 |
| Same, transcripts excluded | 25 | 14/16/20 | 14/16/17 | 16/17/18 |
| Gold transcript rows (supporting), all classes | 7 | 0/1/1 | 1/1/1 | 2/2/2 |
| Gold documentation and blog, Korean without Latin terms, all classes | 25 | 0/0/0 | 2/3/3 | 2/3/3 |
| Same, transcripts excluded | 25 | 0/0/0 | 3/3/4 | 3/3/4 |
| First-proof questions (evaluator's, unsealed), English, all classes | 10 | 3/4/5 | 1/1/1 | 2/2/3 |
| Same, transcripts excluded | 10 | 3/5/5 | 1/1/2 | 2/2/3 |
| First-proof questions, Korean, transcripts excluded | 10 | 0/0/0 | 0/0/0 | 0/0/0 |

One query (embed and scan of 58,061 vectors) took 0.085 s on the PC. With every class searched, 7 of the 25 English documentation and blog questions had a transcript in the hybrid top five.

Reading, replacing the sub-corpus reading of section 5:

1. In English the small local model is level with BM25 and fusion does not help: without transcripts hit at 10 is 20 for BM25, 17 semantic, 18 hybrid; at 3 it is 14, 14 and 16. At n = 25 none of these differences is distinguishable.
2. Korean is not served: 4 of 25 at 10 (the sub-corpus had shown 11 of 25: a pool 25 times smaller flatters the model, as its note said). The first-proof questions in Korean: 0 of 10.
3. The first proof is the weakest area on every method: BM25 finds 5 of 10 at 10, the hybrid 3. The questions are the evaluator's and unsealed, so this is a lead, not a score: the paraphrases a Lead would use for Ontology security, chunk objects and decision logs do not reach the deciding documentation passages.
4. Offline semantic search is mechanically available (no network, under 0.1 s a query, 45 MB of vectors), so F2's change stands as written, with one sharpening: multilingual-e5-small alone is ruled out as the offline embedder for this corpus. The candidates left to measure on the sealed set and the full corpus are a larger local model (the build then takes hours on this PC's CPU and must be resumable, as this run was) and the reader translating its own question into the publisher's English terms before a lexical call (5 of 8 in E1).
5. Nothing here changes F1: BM25 with OR remains the largest measured gain over the installed call (2 of 25 to 18 to 20 of 25).

State left on the PC: <pc-workdir>/fable-corpus-eval (2.2 GB at 21:40Z), now also holding the finished matrix work/emb-multilingual-e5-small.f16.npy, its meta file and work/e9_pc_local_semantic.json; kept by the orchestrator's answer 3. No process of this evaluation runs there. One observation for whoever scripts this path: tailscale ssh to <user>@<pc-check-node> returned outputs under about 1 kB at once but hung on a 6.7 kB output three times at 21:40Z to 21:42Z (timeouts of 40 to 60 s); the file was fetched compressed in 700-byte pieces and its digest compared.
