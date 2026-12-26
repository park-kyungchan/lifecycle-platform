# Read

Purpose: Search, linked object-set reads and count aggregation.

Moved from crates/ont/README.md ("search", "Linked object-set reads", "Count aggregation") at cf328f3c07623d39f300cb3a84599bed30ca258a; requirement ids, "Not included" and "Open" are added when a section's contract changes.

## search
- R1: `qualified` covers the page returned (the scanned heads of this request), not the whole set when `continuation` is present.
- R2: `stale` and `partial` count scanned admitted heads; `stale_sources` lists the sources of every stale scanned head.
- R3: `scanned` now counts admitted candidate heads evaluated on this page; hidden and retracted heads consume neither the scan budget nor lookahead.


- R4: All four readers use the same visible candidate access and one read snapshot per operation.
- R5: The renderer shares its allowance across all pages; `around` shares its per-type allowance across all hops. Numeric limits:

| Reader | Candidate/head allowance | Output/other allowance |
| --- | --- | --- |
- R6: | `search` | 10,000 admitted candidates per page | 1-1,000 rows, default 100 |
- R7: | `around` | 10,000 unique admitted heads per type across all hops; candidates at first hop | 1-3 hops, 10,000 reference entries, 1-1,000 rows (default 100) |
- R8: | `aggregate` | 40,000 admitted candidates per operation | 2 group keys, 1 count metric, 1,000 buckets, 1,024 bytes/group value |
- R9: | `render` | 10,000 admitted candidates across all pages | 1-1,000 displayed rows, default 200; exact omitted count |
- R10: | One observation | `ont_core::MAX_OBSERVATION_BYTES` = 65,536 canonical UTF-8 JSON bytes | `ont_core::MAX_OBSERVATION_ARRAY_ITEMS` = 1,024 items in every array, including nested arrays |
- R11: | `get` history | `ont_store::schema_mode::MAX_HISTORY_OBSERVATIONS` = 100 observations | Newest 100 rows in append order; `basis.older_omitted` counts older rows from SQL metadata after admission; no continuation |

- R12: All observation writers, including renewal, share `ont_core::observation_payload` before writing any row of that observation.
- R13: Either bound refuses `observation_too_large`.
- R14: Indexed ingest rolls back the entire source transaction (reported as `source_failed` with that code); action apply rolls back all edits and the action-log row in its existing IMMEDIATE transaction.
- R15: Other sources in an index run remain independent.

- R19: Hidden heads affect no visible count.
- R21: `get` admits metadata before counting or loading history.
- R22: Its newest-100 window includes the head; `basis.oversized_excluded` counts over-bound nonhead rows left out of that window, without backfilling from older rows.

(Legacy single-file `ont-store` over-bound payload guard and format-4 `?`/`-` posting rules R16–R18, R20, R23–R28 were retired with `ont-store`.)

Candidate selection and search pagination:

- R29: `limit`: 1 to 1,000 matching returned objects, default 100. Continuation means another admitted candidate exists, not necessarily another matching row.
- R30: Scan budget: 10,000 admitted candidates evaluated per page; an additional admitted candidate refuses `result_too_large` unless the row limit was reached.
- R31: Candidates: a `$key` `eq` or `in` leaf reachable through `all` nodes is preferred to the first `eq` or `in` leaf reachable through `all` nodes as the necessary property condition; on the second store core in `search` and `render` (when the chosen condition is not `$key`), every necessary `eq` or `in` leaf reachable through `all` nodes narrows candidates (R32, `read-sql.md` R6). `any`, `none`, other operators and no filter provide no condition and retain an unfiltered scan. Empty `in` is supported.
- R32: A head the selected equality cannot match remains a candidate when a used property holds no value, or a value of another JSON type than its declaration gives (which is the filter value's), when its coverage is partial, or when it is stale, preserving its qualification/exclusion effects. On the second store core, `search` and `render` (never `around`, `aggregate` or action reads, and not when the chosen condition is `$key`) leave out a fresh head of complete coverage on which any necessary `eq` or `in` leaf reachable from the root through `all` nodes is definitely false — holding a value of its declared JSON type that equals none of the leaf's values, or null by `read-sql.md` R11 — as `read-sql.md` R5 and R6 state. The schema version a head was written under does not make it a candidate: every other head changes no object, order, group count or `qualified`, and `read-sql.md` R5 names the members that may differ. In aggregate a used value that does not fit its whole declaration (an enum member, a pattern, a bound, `max_bytes`) also keeps the head a candidate, because R89 excludes and counts it. `scanned` counts candidates; aggregate `oldest_observed_at` is the minimum timestamp of loadable admitted candidates, not excluded fresh/complete heads. Other basis fields keep their definitions.
- R33: Filter bounds remain depth 8, 64 leaves, 100 `in` values; request bytes remain bounded as documented above. No payload is loaded before metadata admission.

- R34: Candidate selection is backed by the store's SQL views (`read-sql.md` R6).
- R44: Unsupported filter forms also use the visibility-aware admission/lookahead loop: intentionally, hidden tails no longer create continuations or consume the old raw-head allowance.

(Legacy format-4 `head_candidates` projection, upgrade and trigger rules R35–R43, R45–R65 were retired with `ont-store`.)

- R105: `object_type` may name an interface (schema-language.md R31): the rows are the heads of the implementing types the principal reads, in byte order of the type names and, within one type, in the order a search of that type gives, each row with its own id (whose `object_type` is its own type) and its own type's title; `where` may name only the properties the interface declares (`undeclared_property` otherwise), each judged by its declared type. `limit`, the scan budget of R30 and every basis field count across the implementing types together, and the envelope pins the interface's domain. `continuation` is `i1:` followed by the interface, the last row's type and its key, each in hexadecimal and joined by `:`, and resumes after that type and key; a token of a search of one object type (`c1:`) stays as it is, and a token that is not one of this interface's search (another prefix, another interface, a type that does not implement it, a malformed part) is `invalid_continuation`. An interface none of whose implementing types the principal reads answers `unavailable`, as a type that does not exist. A search of an object type is unchanged.

## Linked object-set reads

- R66: `ont around` and `ont_search` with `"op":"search_around"` take `{"from":{"object_type":"hold","where":{"eq":["status","active"]}},"path":["task"],"limit":100}`.
- R67: `from` uses the search filter grammar; each of 1 to 3 path entries is a forward or reverse link name from `describe`.
- R68: The whole path is checked before loading heads.
- R69: One SQLite snapshot and one native admission cover the request; metadata admission precedes every payload load, including reverse scans.
- R70: Hidden and missing targets both contribute to `dangling`, with identical answers. Each hop removes duplicate IDs. The final set is sorted by ID, capped at `limit` (default 100, maximum 1,000); `matched` counts the full final set, with no continuation token.
- R71: The first hop uses the filter candidate condition and its unresolved basis. Reverse scans use unfiltered visible candidates; named forward targets use metadata admission.
- R72: At most 10,000 unique admitted heads per type may be loaded across all hops; otherwise the operation refuses `result_too_large`.
- R73: Basis `scanned`, `stale` and `partial` count unique admitted heads used by starting/reverse scans or forward lookups.
- R74: Unresolved filter comparisons contribute `unresolved_excluded`; unresolved used filter/link properties also prevent qualification. `qualified` requires no stale, partial, unresolved-used/excluded or dangling input.
- R75: Stale source entries name the `ont index --source NAME` refresh command.

- R76: Traversal charges at most 10,000 reference entries across all hops, including repeated IDs and missing targets.
- R77: Each admitted source's entire reference array is charged before iteration or target lookups, also in reverse scans; hidden source heads consume no entries.
- R78: Exceeding `MAX_REFERENCE_ENTRIES` refuses `result_too_large` with `max_reference_entries: 10000`.
- R79: Loaded heads are shared without copying their reference arrays before this check.
- R104: Each path entry is resolved among the link types that have the type reached so far as an end, and those are links of that type's own domain (a link's ends are types of its own schema, and object type names are unique across the installed domains, schema-language.md R27). A link of the same forward or reverse name in another installed domain is not followed and is not listed in `available`.
- R106: This extends R104. `from.object_type` may name an interface: the starting set is the heads of the implementing types the principal reads that match `from.where`, which names properties the interface declares; an interface none of whose implementing types the principal reads answers `unavailable`. A path entry is resolved among the links whose `from` is the type reached (forward name), whose `to` is the type reached (reverse name), and, when the type reached is an object type, whose `to` is an interface it implements (reverse name). A forward hop into an interface reaches objects of every implementing type (an id of another type counts in `unresolved_excluded`, as today; a hidden one counts in `dangling`) and the type reached is the interface; a reverse hop of a link into an interface admits a reference to any implementing type. A link whose `to` is an interface is available when the principal reads its `from` and at least one implementing type. The bound of R72 stays per object type: a head reached through an interface counts against its own type; R73, R76 and the row limit hold for the request as a whole. The envelope pins the domain of each type and interface reached.

## Count aggregation

- R80: `ont aggregate` and `ont_search` with `"op":"aggregate"` accept `{"object_type":"instruction_conflict","group_by":["status"],"metrics":["count"]}` and optional `where` using the search filter grammar.
- R81: Only `metrics:["count"]` is supported; other metrics refuse `unsupported_metric` at `/metrics`.
- R82: The answer has `kind: aggregation`, `groups:[{key:{status:"open"},count:0},...]` and basis `scanned`, `unresolved_excluded`, `stale`, `partial`, `oldest_observed_at` (null for no admitted heads), `qualified`, `stale_sources`.
- R83: Read and derive grants are required on the type and on each candidate object's scope, before loading payloads.
- R84: Hidden objects affect no counts.
- R85: Bounds are 40,000 admitted candidates (it holds one page of 256 heads at a time; a scan of 8,873 heads took 0.8 to 1.0 s on 2026-12-25), 2 distinct group properties, 1 metric, 1,000 buckets including enum zero buckets, and 1,024 compact JSON bytes per group value.
- R86: Enum keys expand all declared combinations, including on an empty store when all keys are enums; mixed keys expand for observed non-enum combinations.
- R87: `group_by` may be omitted for zero keys.
- R88: `where` uses search membership, including `unresolved`, `any` and `none`; missing filter values are evaluated by that grammar.
- R89: Historical incompatible filter values are excluded and counted.
- R90: Only matching rows need resolved group values; oversized or incompatible historical group values are excluded and counted, never a request-wide refusal.
- R91: Any exclusion, stale/partial head or unresolved used filter value prevents qualification.

- R92: Group properties must have a declared worst-case compact JSON size <=1,024 bytes; otherwise preflight refuses `unsupported_group_property`, naming the property and a usable declaration, independently of the stored rows:

| Declared type | Size guarantee and admission |
| --- | --- |
- R93: | Enum value type | Largest encoded member; all members must fit. |
- R94: | Boolean | 5 bytes; admitted. |
- R95: | Integer, timestamp | 20 bytes; admitted. |
- R96: | Date | 12 bytes; admitted. |
- R97: | Decimal, including non-enum value types | Unbounded spelling without `max_bytes`; admitted with `max_bytes <=1022` (plus two quotes). |
- R98: | String, including non-enum value types | Unbounded without `max_bytes`; admitted with `max_bytes <=170` (up to six encoded bytes per input byte, plus two quotes). Pattern-derived bounds are not inferred. |
- R99: | Reference | Id fields have length limits, but their worst-case escaped representation exceeds 1,024 bytes; refused. |
- R100: | Array | The global 1,024-item cap does not establish a fitting 1,024-byte group bound; refused. |
- R101: | Struct | Admitted if field-name overhead plus every field's recursively declared bound fits; inner strings have no `max_bytes` declaration. |

- R102: Bucket order compares keys in `group_by` order: enum components follow declared enum order, other components sort by canonical encoded JSON.
- R103: JSON object fields are recursively sorted for identity, independently of map construction order.
