# The decision job

The question: which operational decisions does the LifeCycle take again and again, which cost the most actions, and which of them could the store answer by one call? The job reads the store's own decision records of a UTC date window (requests, closed review verdicts with the summaries of their findings, finding dispositions, hold lifts, waivers, approvals and holds set), asks a model through a half-price Message Batch to put each into a closed form (a decision type, an area, the data it reads, the rule, the action, the role, whether a fixed rule decides it), and counts the decision types by frequency and by cost. For each type a program, never the model, marks which of data, logic, action and security `ontology/work.schema.json` holds. Its first user is the design Lead, whose plan of the area answers from the ten most repeated and the ten costliest types.

Three programs carry it by hand: `build`, `read` and `compare`. None calls a model or the network and none holds a key; `ap-batch-claude` sends the batch and collects the result lines. What the jobs share is in `evals/batch/README.md` and `lib.py`; this job's own shared code is `common.py`, loaded by its path. Standard library only.

## Shared rules

- The output of a program is one JSON line on standard output and standard error stays empty. A refusal is `{"status":"<code>"}` with exit 2 and nothing written; a store that cannot be read is `store_failed`, exit 3. The engine is `ONT_BIN` (default `ont`), called with `--store` when given; `ONT_AGENT` and `ONT_ROLE` are not passed to it. Only `ont search` and `ont log` are called: no program applies anything.
- The window: `--since <YYYY-MM-DD> --until <YYYY-MM-DD>`, UTC dates, since not after until and at most 31 days apart (else `usage`), as the mining job's. A time is in the window when its first ten characters lie within since..until, both included.
- `schema_unreadable` when `ontology/work.schema.json` of the same checkout cannot be read; `academy_path` for an `--out`, `--store`, `--items`, `--results` or catalog path of the Academy, before any file system call on it.

## The items

Each item is one record in the window, keyed `<kind>:<native key or action id>`:

- `request`: a request (current or superseded) whose `said_at` is in the window: its kind, status, route and topic. Never its words or reading (both restricted, never answered by the export read).
- `review`: a closed review whose `closed_at` is in the window, not `abandoned` and not carried: its kind and verdict, its unit's class and lane, and the summaries (at most five) of the findings whose unit or subject is the review's unit (for a review without a unit, whose intent is the review's), first seen in the window and not after the review closed.
- `finding`: a finding `dismissed` or `closed` whose `ended_at` is in the window: its kind, detector, severity, disposition (its state), summary and reason.
- `hold_lift`: a lifted hold whose `lifted_at` is in the window: its subject's type, until and scope (its effect and lift reason are restricted).
- `waiver`, `approval`, `hold_set`: an applied `waive_criterion`, `approve_unit` or `set_hold` row of `ont log` in the window, with its parameters (the criterion's statement and the reason; the unit's class and lane and the reason; the subject's type, until and scope; `effect`, which writes the restricted `hold.effect`, is dropped from the row).

The reads: `ont search` with `"export": true` (the export rule of `evals/batch/README.md`: no restricted property is answered) of `request`, `finding`, `unit`, `intent` and `criterion` over every value of their status or state, of `review` with status `closed` and of `hold` with status `lifted`, each over every page; `ont log` of each of the three action types with `parameters`, and once of every applied action of the window without parameters, whose rows' `edits` give the cost; a row of the three types keeps only the parameters its action declares that write no restricted property (`schema_unreadable` when the schema does not declare the action). An answer that is not `ok`, a search page that is not qualified, a log answer without `rows` or `withheld`, a log row of the three types without `action_id`, `submitted_at` or an object `parameters`, or a continuation given twice, is `store_failed`. No `session_event` or `agent_session` is searched, no report or record file is opened, and no prompt text of a CLI is read.

An item's `subject` is the object it decides about (`<type>:<native key>`): the request's subject, unit, finding or intent; the review's unit or intent; the finding itself; the hold's subject, unit or intent; the criterion waived; the unit approved; the subject held. `actions_on_subject` is the number of applied actions of the window whose edits name that object; the cost of a type is the sum over its items.

## The Academy

An item is the Academy's when (a) its intent is the Academy's by the rule of `evals/batch/mining/README.md` (the intent's directory is a path of the Academy by `lib.is_academy`, or at least one unit of it names a repository and every one that names one names a repository of the Academy), the intent reached through the item's unit, intent, finding, criterion, request or subject; (b) a repository, directory, report or record path, a request's topic, or a word of any text the item would send is of the Academy by `lib.is_academy` (a component beginning `edu-`, `education-` or `academy-`, or `evals/lesson`); or (c) its subject, or an object it names, is of a type the work schema does not declare (an object of another domain, `academy_memory` or `academy_read`), or its log row is of another domain. Such an item is counted `academy_skipped`, is in no file written, and none of its text enters a request.

## The builder

`python3 -I -B evals/batch/decisions/build --since <d> --until <d> --model <id> --out <dir> [--tenth <0..9>] [--max-requests <n>] [--max-tokens <n>] [--store <path>]`

- `--tenth <k>` keeps the items whose key's SHA-256 (of its UTF-8) has a first hex digit that is `k` modulo 10.
- An item's text is its key, its kind, and one line per field, `none` where absent, each control character a space and each field cut on a character boundary (a reason at 1,000 bytes, a summary, statement or until at 300, a scope at 200, a topic at 120). An item whose text the input scan of `scripts/ap-batch-claude` (`scan_items`) would refuse is counted `scan_withheld` and sent in no request.
- The items in the order of their time, then key, up to 20 a request. `params` has exactly `model`, `max_tokens` (an integer from 1,024 to 8,000, default 8,000, the policy's `max_tokens` of job `mining`), `system` (the text of `classify.md`, a blank line, the areas of `areas.json` one per line `<area>: <means>`, a blank line and the store's names: every object type with its properties, the action types, functions, views and grant roles of `ontology/work.schema.json`, sorted), `messages` (one `user` message: one line that asks for one entry per record, a blank line, then the items' texts separated by blank lines) and `output_config` `{"format":{"type":"json_schema","schema":{"type":"object","properties":{"items":{"type":"array","items":<classify.schema.json>}},"required":["items"],"additionalProperties":false}}}`. Nothing of a run is in `params`: the same store, window, tenth and model give the same request bytes.
- The first `--max-requests` (1 to 100,000, default 400, the policy's `max_requests` of job `mining`) requests are written; the items of later ones keep `request` null and are counted `over_max`.
- Written into `--out` (made with mode 0700 when absent; `out_unwritable`), each file under a temporary name and renamed, mode 0600, after every read succeeded. `requests.jsonl`: one request line per request, in item order. `items.json`: `{"job":"decisions","since","until","model","tenth","items":[{"key","kind","at","subject","actions_on_subject","request"}]}`, `request` the `custom_id` of the item's request.
- Standard output: `{"status":"ok","items","requests","academy_skipped","scan_withheld","over_max","out"}`, exit 0.

## The closed form

`classify.schema.json`, one entry per item: `key` (the item's key), `decision_type` (snake_case of at most six words), `area` (one of `areas.json` in its order), `data` (an array of names), `logic` (the rule in one line), `action` (an action name or `none`), `security` (a role or authority) and `fixed_rule` (a boolean); every member required, no other. The areas:

- `next_held_owed`
- `host_placement`
- `account_model_quota`
- `release_install_use`
- `storage_backup`
- `review_merge`
- `request_routing`
- `security_identity`
- `other`

## The reader

`python3 -I -B evals/batch/decisions/read --items <items.json> --results <file>... --out <catalog.json>`

- `items_unreadable` when the file is not of the builder's form; `results_unreadable`. Of the result lines of one request, the first whose `result.type` is `succeeded` is counted, else the first; the lines are counted `skipped` (no result line), `stale` (no request of the items), `duplicate`, `errored`, `refused`, `unreadable` (a cut answer or one without an array `items`) or `read`. Of a read answer each entry is taken when it is of the closed form, its `decision_type` snake_case of at most six words, its key an item of that request and not taken before; an item without such an entry is counted `unread`, an item without a request `unrequested`.
- The marks, by program against `ontology/work.schema.json`: an entry holds `data` when one of its names is an object type, a property, or `type.property` of the schema; `logic` when a word of its rule is the name of a function or a view; `action` when its action is an action type; `security` when its role (with or without a leading `role `) is the role of a grant. A type's mark is true when at least half its items hold it.
- The catalog, written as the builder writes a file into the directory of `--out`: `{"job","window":{"since","until"},"model","items":[{"key","kind","decision_type","area"}],"read","unread","unrequested","types":[{"decision_type","area","count","cost","fixed_rule_share","holds":{"data","logic","action","security"},"examples"}],"top_repeated","top_costly"}`. A type's `area` is its items' most frequent (ties by the order of `areas.json`), `cost` the sum of its items' `actions_on_subject`, `fixed_rule_share` the share of its items with `fixed_rule` true (three decimals), `examples` its first five keys in item order. `types` are ordered by count, then cost, high first, then name; `top_repeated` names the first ten, `top_costly` the first ten by cost, then count, then name.
- Standard output: `{"status":"ok","out","items","read","unread","unrequested","types","lines":{<the seven counts>}}`, exit 0. The reader calls no engine.

## The comparison

`python3 -I -B evals/batch/decisions/compare <catalog a> <catalog b>` prints `{"status":"ok","items_both","types_a","types_b","items_type_differs","types_differ"}`: the items both catalogs typed, the number of types of each, the items of both whose types differ, and the types in one catalog only. `catalog_unreadable` when a file is not a catalog.

## The run

From a checkout at the installed commit, by hand:

```
build --since 2026-11-14 --until 2026-12-14 --model claude-sonnet-5-5 --out <dir1>
ap-batch-claude submit --job mining --requests <dir1>/requests.jsonl
ap-batch-claude collect --batch-id <id> --wait --out <dir2>/results.jsonl
read --items <dir1>/items.json --results <dir2>/results.jsonl --out <intent dir>/decision-catalog-20261214.json
build --since 2026-11-14 --until 2026-12-14 --model claude-sonnet-5-5 --tenth <k> --out <dir3>
```

The tenth's `requests.jsonl` is submitted twice (two batches, two result files); each is read into its own catalog with `read --items <dir3>/items.json`, and `compare <catalog a> <catalog b>` gives the items whose types differ and the types in one catalog only.

The tests are `ci/test_batch_decisions.py`.

## The undo

The programs write only into `--out` and the catalog's path; remove them. Nothing is applied to the store. Reverting the pull request that added these files removes the job.

## What the job does not show

- A decision type is a model's reading of a record's text; two runs of the same items may name types differently, which `compare` counts. The marks are a program's match of names, not a check that the store answers the decision: a rule that names a function in passing (`cost`, `flow`) is marked as held.
- The cost is a count of actions on the same object in the window, not tokens or time.
- Only what the store holds is read: a decision taken in a session and never recorded is not an item.
