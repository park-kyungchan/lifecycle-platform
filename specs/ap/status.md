# What to do next, what waits, what is broken and what is held: `ap status`

Purpose: every agent starts a session with one short read of the store instead of a state file: what is half done, what comes next, what must not happen and the owner's last words, for the program of its directory (R63).
The same verb gives one intent or unit (R13 to R16, R62), one intent in at most forty short lines (`--brief <intent>`), everything that is open (`--all`), a wait until a unit needs the Lead (`--wait`), and how long, how often repaired and how often stopped the merged units took (`--indicators`).
It writes nothing.
What a word, a rule or a refusal code means is answered by `ap explain` (`specs/ap/explain.md`).

## Requirements

- R1: The arguments are `--store <absolute path>`, `--text`, `--all`, one key, `--requests` (with a key only, R42), `--full` (with a key, without `--requests`; R62), and the forms of R23, R34, R43, R55, R61 and R64, each at most once.
  No form at all is the answer of R63, with or without `--text`.
  `--all` with a key or another form, a key that is empty, over 512 bytes, begins with `-` or holds a control character are refused `usage` (field `args`, exit 2) before any call to the store; the retired `--term` is refused so too, and the refusal's `detail` names `ap explain <word>`.
  The verb reads no standard input.
- R2: The verb calls the store only with `get`, `search`, `aggregate`, `read` (for `intent_shown`, `specs/ap/intent.md` R18;
  the door service admits no `read`, so there the single calls answer), `render` and `log` (by `--indicators` and `--wait --since-seq` only), applies no action and writes no file, whatever its arguments (`ap status pc` also asks the PC through `tailscale`, R71;
  the wait of R23 to R33 also reads a policy file, a units directory and the service manager, and still writes nothing).
- R3: Every list is read with `ont search` filtered by required properties only, paged to the end; a page that is not `basis.qualified` is refused `store_answer_unqualified` with the list's name as `field`; rows are then filtered and sorted by the verb.
  For an intent's `criteria` and routed `requests`, `intent_shown` first tries one `ont read` list over domain `work` (0 retries, 10,000 ms bound) with the criterion search (limit 100) and the two request searches narrowed with `eq intent` or `eq subject` first (limit 1,000, still filtered by the key;
  the door service admits no `read`, so there the single calls answer);
  any failure, missing/unqualified/paged answer or unexpected shape falls back to the single searches above (and with more than 10,000 current requests the narrowed list can answer where the old search was refused `result_too_large`).
  `--all` reads only the open units (`stopped`, `accepted`, `running`, `ready`, `draft`) as rows; the closed ones it only counts, by one `ont aggregate` of `unit` by `intent` and `state` for each 100 open intents (none without an open intent), which must be qualified too (list name `units`).
  The `store_busy` retry stays a rule of the single calls.
- R4: With `--all` the answer is one JSON object with `at`, `schema`, `needs_lead`, `requests_unrouted`, `intents`, `units`, `runs`, `findings`, `parked_findings`, `holds`, `delivery`;
  `at` is the member `now` of the envelope of the verb's first answer of the store (seconds since 1970) as UTC to the second, `schema` is that envelope's `schema.work.version`;
  no value the verb prints is typed into it.
  `parked_findings` is `{count, act_or_urgent, excluded, items}` for the `planned` findings whose `intent` is an intent in state `met` or `retired`: `count` is their total, `act_or_urgent` how many have severity `act` or `urgent`, `excluded` how many belong to a lessons, academy or phone intent (an intent key holding `academy`, `lesson` or `phone`, or an ASCII alphanumeric word beginning with `edu`), and `items` the rest ordered as R9 orders findings, each `{finding, severity, kind, intent, intent_status, summary, last_seen_at}`.
- R5: `requests_unrouted` is `{count, oldest}`: the number of current requests with route `unrouted` and the oldest 20 by `said_at`, then key, each `{request, topic, kind, said_at, words_verified}`.
- R6: `intents` holds every intent whose status is `draft`, `assumed` or `confirmed`, by key, each `{intent, status, confirmed, lead_session, outcome, outcome_cut, criteria, units}`: `confirmed` as `ap intent show` gives it;
  `outcome` its first 200 bytes cut back to a character boundary with `outcome_cut` true when cut;
  `criteria` the counts `open`, `pass`, `fail`, `waived` of its criteria;
  `units` the count of its units by state.
- R7: `units` holds every unit in the state `ready`, `running`, `accepted` or `stopped`, ordered `stopped`, `accepted`, `running`, `ready`, then by key, each `{unit, intent, lane, class, wave, state, repository, pull_request, head, depends_on}` (`wave` the unit's, null for a unit without one) with `waits_on` only for `ready` and `stop_cause` only for `stopped`;
  `intent` and `depends_on` are native keys.
- R8: `runs` holds every run with status `running`, oldest `started_at` first, each `{run, unit, intent, role, runtime, model, started_at}`, `unit` and `intent` null where absent.
- R9: `findings` holds every finding `open` or `planned`: `urgent` first, then `act`, then `info`, newest `last_seen_at` first within each, each `{finding, severity, kind, state, summary, last_seen_at}`.
- R10: `holds` holds every `active` hold, oldest `set_at` first, each `{hold, effect, until, subject, unit, intent, scope}`, null where absent: `subject` is `{type, key}` of the hold's `subject`, `unit` and `intent` its key when the subject is of that type.
  A hold written before schema version 24 has no `subject` and reads null in all three.
  Every reading of what a hold names (R14's `here`, R15, R30, R46 and the text forms) reads `subject`; a subject of another type than unit or intent is printed as ` <type> <key>` where a unit is printed.
- R11: `delivery` is `{at, end, tip, target}` of the record `<state>/last.json` (plus `stayed`, an array of `"<result> <name>"` for each checkout row whose `result` is neither `forwarded` nor `current`, omitted when empty;
  a missing or non-string `result` reads `git_failed`), where `<state>` is the member `state` of `/etc/agent-platform/deliver.json` (an absolute path;
  `/var/lib/agent-platform/deliver` when that file cannot be read or has none), both read through the host's `read`;
  when the record cannot be read `delivery` is null and `delivery_unreadable` is true.
- R12: `needs_lead` is an array of `{kind, key, why}` in this order: findings `urgent` and `open` (`why` the summary);
  units `stopped` (the stop cause);
  units `accepted` (waits for the Lead's reading or merge);
  findings `act` and `open`;
  requests `unrouted` whose `said_at` is more than 86,400 seconds before `at`.
- R13: With a key, `pc` is answered as R71 says; any other key is looked up as an intent, then as a unit; neither is `unknown_key` (field `key`); a key that names both prints the intent with `also_unit` true.
- R14: An intent is printed as `ap intent show` prints it (every property, `criteria`, `requests` as R42 bounds them, `requests_count`, `confirmed`), but with its criteria by `added_at`, then key (`ap intent show` orders one draft's criteria by the log), then `units` (all its units, every state: stopped, accepted, running, ready, draft, merged, done, dropped, then by key, the members of R7 and `ended_at`, `merged_commit`), `findings` (every finding in the state `open` or `planned` that belongs to it: its `subject` is the intent or one of its units, or its `intent` is the intent, or its `unit` one of its units;
  the members of R9, in R9's order), `findings_elsewhere` (the number of the other findings in the state `open` of severity `act` or `urgent`, 0 for none;
  `--text` prints it as the line `findings_elsewhere: <n>`), `plan_reviews` (its reviews of kind `plan`, newest `started_at` first, each `{review, head, round, status, verdict, started_at, closed_at}`) and `holds` (every active hold, the members of R10 and `here`: those that name the intent or one of its units first with `here` true).
- R15: With `--full`, a unit is printed with every property it holds, `unit` its key, `reviews` (each `{review, kind, head, round, status, verdict, closed_at, report}`), `runs` (each `{run, role, model, status, state, started_at, ended_at, tokens}`, `tokens` `{input, cache_read, cache_write, output}`), `holds` (the active holds that name it) and `blocked_by` (each unit of `depends_on` that is not `merged` or `done`, `{unit, state}`).
- R16: The reviews and runs of a unit are found through the views `reviews_of_unit` and `runs_of_unit` (the Key column), each read with `get`: a view has no report and no token column and its cells are escaped; a view answer with `truncated` true is `store_answer_unqualified`.
- R17: `--all --text` prints at most 92 plain lines: `status <at> schema work@<n>`, then the sections `NEEDS THE LEAD`, `INTENTS`, `UNITS`, `RUNNING`, `FINDINGS`, `PARKED FINDINGS`, `HOLDS`, `REQUESTS NOT ROUTED`, `DELIVERY` in this order, each with its heading and at most 9 entries and, when cut, `(+N more)`;
  a section without entries prints `none`;
  a line break or control character inside a stored value is a space (R18's form with a key writes `?` instead).
  A unit's line of `UNITS` has ` w<wave>` directly after its class for a unit that has a wave, and is as before for one without.
  `PARKED FINDINGS` lists `parked_findings.items` as `<severity> <kind> <finding> (<intent> <intent_status>): <summary>`, followed when `parked_findings.excluded` is above 0 by one line `<excluded> lessons/academy/phone counted apart`.
- R18: `--text` with a key prints every member as a labelled line, or for a text with a line break as the label and the text's lines each after two spaces, with no bound; a control character other than the line break is `?` (in this form only: R17 writes a control character as a space).
- R19: Retired with the form `--term`, whose question `ap explain` answers.
- R20: Retired with the form `--term`, whose question `ap explain` answers.
- R21: Retired with the form `--term`, whose question `ap explain` answers.
- R22: A refusal is one line `{"error":{"code","field","detail"}}` on standard error with exit 2, the code of a refusal of the store being the store's own; it has a member `explain` where `specs/ap/explain.md` R7 gives one. Every call to `ont` goes through the module `store.rs`.
- R23: `ap status --wait <intent> [--timeout <seconds>] [--since-seq <seq>] [--store <path>]`: `--timeout` is an integer of digits from 30 to 86,400 (default 14,400); `--since-seq` is an unsigned integer of ASCII digits; the intent is a key as R1 shapes one.
  `--wait` with `--text`, a key, a second `--wait`, `--timeout` or `--since-seq`, a `--timeout` or `--since-seq` without `--wait`, and a timeout or sequence not of those forms are `usage` (field `args`, exit 2) before any call.
  An intent the store does not have is `unknown_intent` (field `intent`, exit 2) at once, at any reading, even with `--since-seq`.
- R24: The wait applies no action, writes no file or directory and reads no host policy or service manager: it reads only the store (R2's calls, one `get` of the intent and the searches of R3 for units, findings and merges), and starts nothing.
- R25: The first reading is of the units of the intent (every state), the open findings of every intent, and the merges of the intent (every status); then a reading every 30 seconds (the trait's `pause`) until a reason of R26 to R29 or R59 holds or the timeout passes.
  With `--since-seq <seq>`, the wait polls every 5 seconds: after confirming the intent exists (`unknown_intent`, exit 2), it queries `ont log` with `{"outcome":"applied","limit":1,"head_seq":true}` before the first pause and on each 5-second poll, waking immediately with `{"reason":"seq_advanced","unit":null,"finding":null,"seq_from":<seq>,"seq_to":<head_seq>,"at":<UTC>}` when `head_seq > seq`;
  when `head_seq` is `null` (withheld for restricted roles), it falls back to `reading()` every 5 seconds while preserving the 3-consecutive-error stop (R33).
  The answer is one JSON object `{reason, unit, finding, at}` (or `{reason, unit, finding, merge, outcome, at}` for R59's `merge_closed` and `merge_installed`, or `{reason, unit, finding, seq_from, seq_to, at}` for `seq_advanced`) and a line break, exit 0: `unit` and `finding` the key or null (`unit` null or the merge's unit for R59), `at` the member `now` of the envelope of the first answer of the store in the reading that gave the reason (of the last reading that succeeded for `timeout`) as UTC to the second, as R4 writes it.
- R26: `unit_accepted`: a unit of the intent of class `contract` or `effect` that waits for the Lead's `approve` (`approved_head` not equal to `head`) is `accepted` with another `head` than at the first reading, or was not `accepted` then. A `plain` unit, and one whose head is approved, gives none.
- R27: `unit_stopped`: a unit of the intent is `stopped` with another `ended_at` than at the first reading, or was not `stopped` then.
- R28: `finding`: the open findings (state `open`) of a severity other than `info`, of any intent, hold a key the first reading did not hold, and the finding of that key is of severity `urgent` (of any intent), or of severity `act` and about the intent or the host: its `subject` is the intent, one of its units (the units of the intent in that reading) or an object of type `host`, or it was planned into them (its `intent` the intent or its `unit` one of its units, as R14 reads it).
  A new finding of severity `act` of another intent, or about nothing of these, gives no reason; it stays in `ap status --all` (R9, R14's `findings_elsewhere`).
  The answers of `ap status` without `--wait` do not change.
- R29: `all_ended`: every unit of the intent is `merged`, `done` or `dropped` and no merge of the intent is `queued`, `started`, or `closed` with `outcome` `landed` and no `installed_at`; an intent with no unit and no such merge ends so at once.
- R30: Retired with the dispatch pass.
- R31: Retired with the dispatch pass.
- R32: `timeout`: the timeout in seconds, counted by the trait's `now` from the first reading, has passed after a reading; `unit` and `finding` are null. When two reasons hold at one reading the first in order is given (R26, R27, R28, R59, R29), and among units or merges the smallest key.
- R33: A reading that fails (a store call) is no reason: the wait goes on at the next reading and compares with the first reading that succeeded; the third failed reading in a row ends it with that error, and a timeout with no reading that succeeded ends it with the last error, each exit 3.

- R34: `ap status --indicators [<intent>] [--text] [--store <path>]`: the intent is a key as R1 shapes one.
  `--indicators` with `--wait`, `--timeout`, a second key or a second `--indicators` is `usage` (field `args`, exit 2) before any call.
  An intent the store does not have is `unknown_intent` (field `intent`, exit 2) after one `get` of it.
  The form applies no action, writes no file and reads no file.
- R35: The answer is one JSON object `{at, units, summary}` and a line break; `at` as R4 gives it (the `now` of the envelope of the first answer of the store).
  `units` holds one row for each unit in the state `merged` (those of the intent when one is named, else every one), ordered by key, each `{unit, intent, class, implementer, started_at, merged_at, minutes, rounds, repairs, first_verdict, stops, tokens}` and, only when R39 says so, `log_cut` true: `intent` the native key or null, `implementer` `{runtime, model, effort}` of the unit's page or null.
  The units are one `ont search` by `state` (R3); with none, the log is not read.
- R36: `started_at` is the `submitted_at` of the unit's first `start_unit` row of the log, `merged_at` that of its `merge_unit` row, `minutes` the time between them rounded down to the minute (null where either is null or the merge is earlier than the start), `stops` the `cause` of each of its `stop_unit` rows in the order they were applied, and `stop_scopes` the list of the same length and order that says where each stop's cause lies, computed when the indicators are read, so no stop's detail changes: the top-level string member `scope` of the row's `detail` when the detail parses as a JSON object that holds one (the stops `check_failed` and `base_check_failed` of the driver's retired local check hold one);
  else by this table and no judgement: `check_failed` without a scope (no rerun ran) `diff`, a departure from the design's invariant I2 that this requirement states;
  `base_check_failed` `base`;
  `page_cannot_hold` and `acceptance_not_runnable` `page`;
  `merge_conflict` `base`;
  `acceptance_failed`, `secret_in_diff`, `path_outside_write_set`, `protected_path_changed`, `repair_limit` and `unresolved_threads` `diff`;
  `lead_rejected` null (the Lead's act, not a stop of the run);
  every other cause `platform`.
  The table scopes the stops recorded before it as well.
  A `start_unit` row after the first (a unit started again) is not read.
- R37: `rounds` is the number of the unit's reviews of kind `packet` whose status is `closed` and whose verdict is `accept` or `repair` (an `abandoned` verdict, a review `running` or `revoked`, and a review of another kind are none), a review with `carried_from` left out of that count alone (one `carry_review` made: a verdict but not a round);
  `first_verdict` the verdict of the first of them by `closed_at`, then key (null with none);
  `repairs` the number of its runs of role `fixer`;
  `tokens` an object by role of its runs, each `{input, cache_read, cache_write, output}` the sum of the run objects' `input_tokens`, `cache_read_tokens`, `cache_write_tokens`, `output_tokens` over the role's runs that hold the member, null where none of them does.
  The reviews and runs are read in bulk by qualified `ont search` (R3) rather than per-unit view renders, and matched in the verb by `unit`.
- R38: The log is read with `ont log` for each of `start_unit`, `merge_unit` and `stop_unit` once, as `{"action_type", "outcome": "applied", "parameters": true, "limit": 100}`, followed by `continuation` to the end (a repeated continuation is `store_answer_unreadable`, field `log`, as is an answer without `rows` or `withheld`);
  the verb keeps the rows whose `parameters.unit.native_key` is the unit's and reverses them (the log answers newest first) before "first" and "in order" are read.
  The reading is one public function of `store.rs`.
- R39: A merged unit with no `start_unit` row or no `merge_unit` row has those members null and `log_cut` true.
  A `withheld` above 0 in the answer for an action type makes that action's members null (`started_at` and `minutes`; `merged_at` and `minutes`; `stops` and `stop_scopes`) and `log_cut` true on every row.
  No row of `stop_unit` is no stop (`stops` and `stop_scopes` empty), not a cut.
- R40: `summary` is `{count, median_minutes, median_rounds, median_repairs, first_accept_share, stops_outside_diff_per_unit, page_stops, unscoped}`: the count of rows;
  the median of `minutes`, of `rounds` and of `repairs` over the rows where the member is not null (the mean of the two middle values for an even count, null with no value);
  the share of the rows with a `first_verdict` whose `first_verdict` is `accept`, rounded to three places (null when no row has one);
  `stops_outside_diff_per_unit` the number of stops whose scope (R36) is set and not `diff`, divided by the number of rows whose `stops` is not null, rounded to three places as `first_accept_share` is (null when no row has `stops`);
  `page_stops` the number of stops of scope `page`;
  `unscoped` the number of stops whose scope is null.
  No member counts branch updates: every call applies as one actor and the log does not tell one update from another.
- R41: `--text` prints one line for each row, in the order of R35, then one line of the summary: `<unit> <intent> <class> <runtime>/<model>/<effort> <started_at> <merged_at> <minutes> <rounds> <repairs> <first_verdict> <stops> <tokens>` and ` log_cut` when cut;
  a null member is `-`, `stops` are the causes joined by `,`, each followed by `:<scope>` when its scope (R36) is set (`none` when empty, `-` when null), `tokens` are `<role>:<input>/<cache_read>/<cache_write>/<output>` joined by `,` by role (`-` with no run);
  then `summary <count> units median minutes <m> rounds <r> repairs <p> first accepted <share> outside_diff=<stops_outside_diff_per_unit> page_stops=<page_stops> unscoped=<unscoped>`, a number in the form JSON writes it (`0.0`).
  A control character in a stored value is a space.

- R42: `requests` of an intent in R14, as JSON and as `--text`, holds the newest five of the requests routed to it (still the rows of `ap intent show`, oldest first by `said_at`), and `requests_count` the number of all of them;
  with `--requests` (allowed only with a key, with or without `--text`;
  for a key that names only a unit it changes nothing and that answer has neither member) `requests` holds every one.
  The cut is made by `ap status`: the answer of `ap intent show` does not change.
- R43: `ap status --brief [<intent>] [--directory <absolute path>] [--store <path>]`: the intent is a key as R1 shapes one.
  Without an intent it is the answer of R63, for `--directory` or the working directory (a working directory that cannot be read as text is `io_error`, field `directory`, exit 2).
  With an intent it is the block of R44 to R46; a key that is not an intent is `unknown_intent` (field `intent`, exit 2).
  `--brief` takes only `--store` and `--directory`: with `--text`, `--requests`, a key, `--wait`, `--timeout`, `--indicators`, a second `--brief` or a second `--directory` it is `usage` (field `args`, exit 2) before any call;
  an intent together with `--directory`, a `--directory` without `--brief`, one that is not absolute and one with a control character are `usage`.
  The answer is plain text, not JSON.
- R44: The brief of an intent is one block of at most 40 lines, each at most 120 bytes with its line break (a longer line is cut at a character boundary);
  each line begins with the label of its section (`status`, `next`, `criterion`, `unit`, `needs`, `hold`, `delivery`);
  a line break or control character inside a stored value is a space.
  The bound holds whatever the store holds.
- R45: The sections of a block come in this order, each with its cap of lines, every line `(+N more)` or `(+N elsewhere...)` counting inside its cap, and the caps sum to 40: `status` (2: the intent, its status and who confirmed it, then its Lead's session, `-` when it has none);
  `next` (3: the intent's `notes` from their first byte, each line `next ` and the next bytes cut back to a character boundary, at most three lines, `next -` for none);
  `criterion` (4: one line of counts by state (`criterion open 1, pass 2`, `criterion none` for no criterion), then `criterion <key> fail` for each criterion in the state `fail`, by `added_at` then key);
  `unit` (18: one line of counts by state in the order of R7 and R14, a unit whose `deferred_by` is set being left out of them and counted as `deferred <N>` at the end of that line, `unit none` for no unit;
  then, in this order, `unit <key> stopped <class> stopped: <cause>` for each stopped unit (`-` for a missing cause);
  `unit <key> accepted <class> waits lead: approve <head, 7 characters>` for each accepted unit of class `contract` or `effect` whose `approved_head` is absent or differs from its `head` (`-` for an absent head), else `unit <key> accepted <class> waits: merge`;
  `unit <key> use owed` for each merged unit whose `use` is present, does not begin `none:` and whose `used_at` is absent;
  `unit <key> running <class> <minutes> min` for each running unit, the minutes from its `started_at` to the store's clock (`-` without one);
  `unit <key> ready <class> waits on <waits_on>` for each ready unit;
  then `unit <key> deferred` for each deferred unit;
  each group by key);
  `needs` (6);
  `hold` (6);
  `delivery` (1).
  A section cut to its cap shows its entries less enough to hold the line `<label> (+N more)`, N the entries not shown, dropped from the end;
  the lines of the `unit` section are dropped from the end of the deferred units first, then of the ready ones, the running ones, the owed uses, the waiting ones and the stopped ones.
  A stopped unit, a unit that waits for the Lead, an owed use and a hold are never dropped to make room for another section: no section lends lines to another.
- R46: `needs` holds, as `needs finding <key> <severity>: <summary>`, the findings in the state `open` whose `subject` is the intent or one of its units (or that were planned into them: their `intent` or `unit`), newest `last_seen_at` first, then key;
  then, when above 0, one line `needs (+N elsewhere: ap status --all)`, N the other open findings of severity `act` or `urgent`, and the line `needs (+N more)` of R45 comes before it when the own entries do not fit in the cap less that line.
  `hold` holds the active holds whose `subject` is the intent, one of its units or an object of type `host`, oldest `set_at` first, as `hold <effect> until <until>` with the type and key of the subject and the scope the hold names;
  then, when above 0, one line `hold (+N elsewhere)` for the other active holds, after the line `hold (+N more)` where the own entries do not fit.
  A line `(+0 ...)` is never printed.
  `delivery` is the record of R11 as `delivery <at> <end> tip <tip> target <target>` (followed by `stayed` entries joined by spaces when non-empty; if that exceeds the 119-byte bound, `tip` is cut to 7 characters and `target` omitted so the stayed names stay visible), or `delivery unreadable`.

- R54: Each row of R35 holds two members more: `ran` and `kind`.
  `ran` is `{runtime, model}` of the unit's run of role `implementer` that holds the most messages, or null when the unit has no such run (the runs read as R37 reads them; the page's planned tier stays in `implementer`).
  A run's messages are the sum of the `messages` of its `days` (a run without `days` counts 0); runs that tie go to the latest `started_at`, then to the smallest run key.
  `runtime` is the run's `runtime`, `model` its `served_by` when it has one, else its `model`.
  `kind` is the unit's `kind`, null for a unit that has none (one merged before kinds existed).
  `--text` (R41) does not print them, and no other member of a row changes.

- R55: `ap status --quota [--text]` is local and takes no other arguments.
  It enumerates unique runtime and account-directory pairs from the host policy's `accounts` under `agy`, `claude`, and `codex`, including role and model routes.
  The JSON answer is `{accounts, allowed_models}`.
  Each account row names `runtime`, `account`, `routes`, `source`, `status` (`live`, `stale`, `observed` or `unavailable`), `read_at` (UTC, the time the reading was made), `windows`, and `reason`.
  The verb makes no dispatch decision and applies no store action.
- R56: AGY uses `agy usage --json` in a temporary private home holding only a 0600 copy of the configured account's sign-in file, and Codex uses `codex app-server` and `account/rateLimits/read` after initialization in a temporary private home holding only a link to the configured account's `auth.json`, so that a sign-in Codex renews during the probe reaches the account instead of being lost with the home.
  Generated CLI configuration, locks, and SQLite state stay inside those temporary homes, which the command removes after each probe; a home that an ended probe left behind is removed by a later read once it is ten minutes old.
  Each live probe has a 15-second bound and uses no model prompt.
  A successful probe yields `status: "live"`; missing or unusable data yields `status: "unavailable"` and an empty list for that account.
  The windows report available provider groups, percentages remaining and UTC reset times.
  An absent reset remains null, a window whose percentage is missing or out of range is kept with `remaining_percent: null` (not dropped), and a disabled AGY window has `remaining_percent: null`.
  Every Codex window keeps the source `limitId` in `limit_id`;
  when `rateLimitsByLimitId` holds a `"codex"` limit with at least one window, only that limit carries `pool: "codex"` for routing while other limits keep their own `limitId` as `pool`, and otherwise (including a non-`"codex"` `rateLimits` fallback) every Codex window carries `pool: "codex"` for routing.
  For routing, an AGY account's routed pool is the pool of the route's model (`specs/ap/policy.md` R22: `"Gemini Models"`, or `"Claude and GPT models"` for a `claude-`/`gpt-` model) and a Codex account's the `"codex"` pool;
  the account's remaining percentage is the minimum over all windows of its routed pool, counting a disabled window or null `remaining_percent` as 0 (not routable under a positive threshold).
- R57: A Claude account is read from Anthropic's usage endpoint, whose answer covers every use of the account on any host.
  One helper process reads the access token of the account's `.credentials.json` in its own memory, asks once without following a redirect, and prints only the `five_hour` and `seven_day` windows;
  the token is never printed, stored, passed as an argument or renewed, and an expired one makes no request (reason `sign_in_expired`;
  `rate_limited` when the endpoint asks to wait).
  Such a row is `live` with the source `anthropic_usage`.
  Only when there is neither a live nor a stale reading (R60) does the account report `status: "observed"` with the source `claude_stage_record`: the latest completed stage record per window of the preceding eight days, matched to an unambiguous policy account by directory basename.
  A run whose `account` is not the basename of a policy Claude account but the label a PC stage records for its runs (`pc-<the user of stages.ssh>`, `crates/ap/src/run/pc.rs`) counts for the policy's Claude account when the policy has exactly one Claude account directory, the latest `observed_at` per window over both;
  with more than one it matches none, and an account without an observation of its own then reads `unavailable` with reason `ambiguous_account`.
  Each window gives its actual `observed_at` (the run's `ended_at`) and any recorded percentage and reset time.
  Missing or unreadable observations yield `status: "unavailable"`.
  No extra model turn is charged to obtain this record.
  The quota view prints selected quota metadata only.
  For every runtime, a window whose `resets_at` is at or before the time of the answer is dropped, never shown or carried (its reading is of a window that has reset since);
  an account left with no window is `status: "unavailable"` with reason `reset_passed`, and a route reads only the windows that remain.
- R60: One reading serves every consumer.
  `ap status --quota`, the routes of `specs/ap/policy.md` R22 and `ap watch --feed-quota` take the last reading of each account from one file, `/var/lib/agent-platform/usage.json` (`AP_USAGE_FILE` names another;
  a call with `AP_POLICY_FILE` and without `AP_USAGE_FILE` keeps none), mode 0600, which holds the rows of R55 with percentages, times and sources and never a secret.
  An account is read again only when it was last tried two minutes ago or more, when one of its windows has reset since a read that did not fail, or when the clock went back.
  After a failed read the wait doubles, up to half an hour, also when a window resets meanwhile; an expired sign-in keeps the two minutes, because it costs no request.
  One caller reads at a time under `usage.json.lock`, all accounts at once, and the callers that waited take its reading.
  After a failed read the last good reading of the last hour stands with `status: "stale"`, the `reason` of the failure and its own `read_at`; it is never shown as live.
  No wait keeps it longer: the first call after the hour reads the account again and, when that fails too, gives what R57 gives or `unavailable`.
  A stale row and an observed one say only that there was room, so a route or a picker (`agy-pick`, `claude-pick`) takes such an account only when no account with a live reading has room, and then says so (`specs/ap/policy.md` R22).
  Each window with a percentage also holds its pace: `used_percent_per_hour` over the readings kept of the last 90 minutes (of the last 24 hours for a window longer than a day), or over the window since its start while those readings span too little, null while neither says anything;
  and `full_at`, the time the limit is reached at that pace, null when the reset comes first.
  The file keeps those readings as `samples` (`[seconds since 1970, percent used]`, about 50 at most), which the answer leaves out.
  `--text` prints a line of columns and one line for each account and pool: the age of the reading (or `STALE` with age and reason), then for each window used and left percent, the time to the reset and `ok`, `FULL in <time>`, `SPENT` or `pace unknown` (`7d-<model>` names the week of one model);
  the answer for four accounts stays under 600 bytes.
- R58: Retired with the removal of `ap status --sql-brief`.
- R59: Merge wait reasons (between R28 and R29 in R32's order): `merge_installed` (a merge of the intent is `closed` with `installed_at` present and was not so at the first reading) and `merge_closed` (a merge of the intent is `closed` with another `closed_at` than at the first reading, or was not `closed` then).
  Both answer `{reason, unit, finding, merge, outcome, at}`, with `unit` null or the merge's unit native key, `finding` null, `merge` the merge's key, and `outcome` the merge's `outcome`.
- R61: `ap status --wait --pr <n> [--repo <repository>] [--installed] [--timeout <seconds>] [--store <path>]` waits on one pull request.
  `<n>` is a positive integer; `--repo` is `owner/name` or the name alone; `--timeout` is as in R23.
  `--pr` without `--wait`, `--wait` with neither an intent nor `--pr` or with both, `--repo` or `--installed` without `--pr`, and `--pr` with `--since-seq`, `--text` or a key are `usage`.
  Each reading is one search of the merges of that number (a required property), and the newest by `queued_at`, then key, counts.
  No such merge is `unknown_pull_request` (field `pr`, exit 2), and merges of two repositories without `--repo` are `ambiguous_repository` (field `repo`, exit 2).
  The wait answers at its first reading when the merge has already ended: `refused` for a merge closed with an outcome other than `landed`, `installed` for a landed one with `installed_at`, and `landed` for another landed one unless `--installed` is given.
  Otherwise it reads every 15 seconds; at the timeout it answers `timeout` with the state it last read, and a third failed reading in a row ends it with exit 3.
  The answer is `{reason, repository, pull_request, merge, status, outcome, detail, check, merged_commit, closed_at, installed_at, at}`: `check` is the merge's `check_conclusion`, `detail` its first 200 bytes.
  A request that was refused before it reached the store has no merge, and its caller got the refusal.
- R62: `ap status <unit>` without `--full` is the short answer, under 2 KB: `{unit, intent, state, class, lane, repository, pull_request, head, merged_commit, stop_cause, stop_detail, last_review, full}`, a member the unit does not hold left out.
  `stop_detail` is one line of at most 700 bytes, with `stop_detail_cut` true when cut.
  `last_review` is `{review, kind, round, status, verdict, closed_at, report}` of the newest closed review of the unit, else of the newest started, else null; it is found through the view `reviews_of_unit` and one `get`.
  With active holds that name the unit come `holds_count` and the oldest three `holds`, each `{hold, effect}`; with dependencies that are not `merged` or `done` come `blocked_by_count` and at most three `blocked_by`.
  `full` names the command of R15.
- R63: `ap status` and `ap status --brief` without an intent print the brief of a session for the directory of R43: where it stands, what is half done, what comes next, what must not happen and the owner's last words here.
  (a) The place.
  The table of programs (`/root/workspace/platforms/lifecycle-platform/host/programs.json`, `AP_PROGRAMS_FILE` names another: a list of rows with `name`, `directory`, `also`, `intent`, `repositories`, `data`) names the program that has the directory in `directory` or `also`, on a path boundary, the deepest first.
  The work root and `lead/` below it are the desk of the head Lead: no program, and every program is shown.
  Where no row names the directory, and without a table, the open intent (`draft`, `assumed`, `confirmed`) with the deepest `directory` around it stands for the program, then the newest by the later of `amended_at` and `noted_at`;
  without one it is the desk, with the newest three open intents where there is no table.
  A table that is there and has a malformed row counts as none, and a line says so.
  (b) The lines, in this order, a line without content left out: the program with its intent, status and Lead (`alive` when a file of `~/.claude/sessions` names the session and a process with its start time), and its repositories;
  `waits for approval`: the number of `accepted` units of the intent of class `contract` or `effect` whose `approved_head` is not their `head`, each with its head (R26);
  `half done`: plans that are out (a `ledger.jsonl` in `<home>/try/<outcome>/<plan>.d/` with a piece given and nothing back since the last check), the other units `stopped` or `accepted` of the intent, the worktrees in `<home>/wt` that hold a commit or a file that is not in `origin/main` (`?` when Git cannot say;
  no lock is taken and no hook runs;
  no look begins after two seconds, and what was not looked at is counted;
  where the table alone settles the place, Git is asked at the same time as the store, not after it), and the number of worktrees in the homes of `also`;
  `next` (the line `next:` of `notes`, or the next line with words after a bare one, else the first line with words) and `due` (the line `due:`);
  the active holds (R64) as `must not (until: <until>): <effect>`, or `must not: no hold is active`; the line `- Must not:` of the `AGENTS.md` of the home;
  the newest two open `urgent` findings, the others counted with the member `findings` of `ap status --all`; the number of open questions to the user, which at the desk stays whole while other lines give way (R64);
  the newest three of the owner's words of the last three days that are verified, not set aside, and were typed in a home of the program or routed to its intent; the number of unrouted requests typed there; at the desk also the directories of the work root that belong to no program;
  the census (R70);
  the call that prints the first rules; `more`.
  (c) A failed read of holds, intents, units, questions or findings is returned as its refusal with no brief, never as "no holds". The owner's words and the unrouted requests are asked once within four seconds, and a failure is a line.
  In the brief of a hook (`specs/ap/request.md` R30) every list is asked so.
  (d) A call that Antigravity runs (it sets `ANTIGRAVITY_CONVERSATION_ID`) answers a model of Google: the owner's words stand in the brief only for a program whose `data` is `none`, as in the brief its hook gives (`specs/ap/request.md` R30).
- R64: The whole brief of R63 is at most 1,500 bytes.
  When it is longer, lines give way in a fixed order, the words of others than the newest and the `AGENTS.md` first, cut with `...` to a least length or left out.
  A hold is never silent: the newest six are shown, each with its end and at least 80 bytes, and a line counts the older ones and names the call that shows every one: `ap status --all` without `--text`, whose list R17 cuts.
  `ap status --rules`, which takes no other argument, prints the current principles whose `order_key` begins with `00.`, ordered by it and then by key, each whole on one line under `first rules:`.
- R65: Retired with the short brief that reads objects directly without sql_front_door.
- R66: A store that does not answer.
  `ont` then prints `store_failure@<place>` in place of an answer.
  Every form of this verb, and every verb of `ap` that calls the store through `store.rs`, refuses with the code and the exit status of an unreadable answer (`store_answer_unreadable`), and `detail` is one sentence for the agent: holds are unknown, do reversible work in Git only, keep the owner's words in the task directory, and do not merge, deliver or delete.
  A call of `ont` that passes its time bound keeps `process_failed` and says the same in `detail.store`.
- R67: Retired with the short brief; parked findings stay in ap status --all.
- R68: A count or list of `open` criteria over more than one intent holds only those of intents that are neither `met` nor `retired`: the open criteria of a retired intent ended with it (`specs/ap/intent.md` R31).
  In `ap` this is the member `criteria` of R6 and its line in `--text`.
  An answer about one intent asked by its key (R14, R45) still shows that intent's criteria as the store holds them, whatever its status.
- R69: Retired with the short brief and removal of the directory form line.
- R70: The brief of R63 holds at most one line `census` of what the daily `ap-census` wrote to `/var/lib/agent-platform/place/census.json`.
  At the desk and in the program `host` it counts all rows by kind (`rise`, `new`, `over limit`) and the names of `first_day`, then names the two worst paths, each cut to 70 bytes: the largest `rise` above 0 first, then a `new` one, said as new because nobody measured it, then the largest `mb`.
  In another program it counts and names only the rows whose `program` is that program, and without one there is no line.
  An `at` more than 36 hours old and the number of entries in `unread` stand in the same line before the counts.
  Without the file the desk and `host` say so when `/etc/systemd/system/ap-place.service` runs `ap-census`; on a machine where it does not, nothing is said.
  A file that is there and is no whole census (a member `at`, `unread`, `first_day` or `rows`, or a member of a row, missing or not in the form that `ap-census` writes, or an `at` more than an hour ahead) is said at the desk and in `host` as one that cannot be read, never taken for a clean or a fresh one;
  it never refuses the brief.
- R71: `ap status pc`: does the PC take work now, and if not, why?
  (a) The key `pc`, without `--requests` and `--full`, is answered here when the policy file has `hosts.pc`; without a policy file or without that member the key goes on as R13 has every other.
  A policy that is there and that cannot be read, or whose `hosts` is not of the form of `specs/ap/policy.md`, is `policy_invalid` (field `policy`, exit 2).
  No other key reads the policy.
  (b) It asks at this minute, writes and removes nothing, and ends 0 whenever it printed its lines: the answer is in the words.
  It ends within 90 seconds: 25 for the store in all, then for each door 12 for the ping and 20 for the question, or 5 to ask this server's own network when no name answered; what gave no answer in its time is not known.
  It reads `contact.json` of the battery guard (point f, and `AP_BATTERY_STATE_DIR` names another directory), Windows' free memory as `specs/ap/check.md` R4 reads it, the files of `pc-patches` (`specs/ap/run.md` R88), and from the store the active holds, the runs with the status `running`, and the runs started from one day before the absence;
  the host of a run and of a hold is compared here (R3).
  (c) The PC takes work when the placement itself says so; no condition of it stands a second time in this verb.
  The door `tests` (`hosts.pc.ssh`) gets the ping and the probe of `specs/ap/check.md` R4, judged with Windows' reading by the function that places `ap check`.
  The door `agents` (`hosts.pc.stages.ssh`) gets the ping and the probe of `specs/ap/run.md` R58 for the runtime `agy`, which renews no sign-in, judged by the function that places `ap run`, once for an author and once for a reviewer, with the places that are given here and not yet shown there.
  A name that does not answer the ping is asked no further; when none answers, `tailscale status` of this server tells a PC that is away from a network that does not work here.
  What the placement asks besides is named in the line `not asked:`.
  (d) The first line is `pc: away` when no name answers and this server's network works;
  else `held` with an active hold on host `pc`;
  else `not well` when `do:` names anything but a wait for an order's end;
  else `busy` when it names that wait, because the PC has as many orders as it may have;
  else `well`.
  So `well` and `do: nothing` always stand together.
  (e) It prints plain lines, with and without `--text`, always all and in this order, times in UTC as `HH:MM`, with the day before them when it is not today:
  `now:` each door with `answer`, `answer but TAKE NOTHING`, `TAKE NO AUTHOR` or `TAKE NO REVIEWER` and why, `NO ANSWER` or `NOT ASKED`, and Windows' memory, when the policy names it, as `<n> MB free` or `NO READING (<absent, stale or null>)`.
  `away:` since when, or the last absence that ended within 24 hours with its length and whether the PC's Linux was started anew, or `not in the last 24 hours`; for a time in which nobody watched it says that it is not known.
  `battery:` the last reading and its time; without mains `do:` asks for the charger, whatever is left.
  `watched:` `yes` when the guard asked within the last 5 minutes, else `NO`.
  `orders there now:` the runs on `pc` whose `ap run` lives, or whose record cannot be read.
  `orders caught by the gap:` the runs on `pc` that began before the end of the absence of `away:` and had not ended at its beginning; one whose `ap run` is gone counts only when it began at most 25 hours before the absence, because no run lasts longer (`specs/ap/run.md` R25).
  `other lost orders:` every other run on `pc` that the store calls `running` and whose `ap run` is gone.
  Each order has a line with its role, model, start, state and key in the store, which holds its record; after ten the others are counted.
  `patches still on the PC:` how many authors' patches are not fetched yet.
  `held:` `no`, or how many holds and since when; their words are read with `ap status --all`.
  `not asked:` what the placement asks and this verb does not.
  `do:` `nothing`, or a half-sentence for each thing that is not as it should be: also for each source that cannot be read, a guard that does not watch, has had no answer for 5 minutes or wrote down less than it should, and an order that was caught or lost and did not end `ok`.
  A source that fails takes no other line with it: its own line says that it is not known.
  No login, address or machine name is printed: no free text of the store or of a path is printed at all, and a role, a model, a state or a key that holds one, in any letter case, or that is no plain word, reads `(not shown)`.
  A run that the store calls `running` is believed only as far as its record: one that names another state has ended so, and one whose `ap run` is gone is `lost`; a record that cannot be read counts as gone when the run began 25 hours ago or more.
  (f) `scripts/ap-battery-guard` writes `contact.json` after every reading of its watch, mode 0600, by a temporary file and a rename: `asked_at`;
  `watching_since`, the start of the present row of questions with less than 5 minutes between them;
  `answered_at`, `boot_id`, `battery` and `mains` of the last answer;
  and `last_gap` `{from, to, restarted}`, written when an answer comes 5 minutes or more after the last one, null before the first, its `from` never before `watching_since`, and `restarted` null when one of the two boot ids is not known.
  A missing or broken file is a fresh start and is replaced, a failure to write it is said once in the log, its verb `check` writes none, and no decision of the guard reads it.

## Interface

`ap status [--store <path>]`, `ap status <key> [--requests | --full] [--text] [--store <path>]`, `ap status pc [--text] [--store <path>]`, `ap status --all [--text] [--store <path>]`, `ap status --wait --pr <n> [--repo <repository>] [--installed] [--timeout <seconds>] [--store <path>]`, `ap status --brief [<intent>] [--directory <absolute path>] [--store <path>]`, `ap status --rules`, `ap status --wait <intent> [--timeout <seconds>] [--since-seq <seq>] [--store <path>]`, `ap status --indicators [<intent>] [--text] [--store <path>]` and `ap status --quota [--text]`.
Without `--text` one JSON object and a line break; with it plain lines (the wait has no `--text`; the answers of R43, R63 and R71 are plain lines).
The members are named in R4 to R16, R25, R35 to R42 and R54 to R62; an intent with a key holds `findings_elsewhere` after `findings` (R14).

Codes of `ap` itself: `usage`, `unknown_key`, `store_answer_unreadable`, `store_answer_unqualified`, `process_failed`; a refusal of the store passes on the store's code.
`--quota` adds `policy_absent` and `policy_invalid` (exit 2, R22), the key `pc` adds `policy_invalid` (exit 2, R71).
`--indicators` and `--brief` with an intent add `unknown_intent` (exit 2); the answer of R63 adds `io_error` (field `directory`, exit 2).
The wait adds `unknown_intent` (exit 2) and, as an error that ends it with exit 3, the store's failures and `process_failed`.

## Not included

- No report card, no chart, no cost in money, no comparison across intents, no web page; no indicators of a unit of the old form (it has no unit object); no reason for a unit that waits on a constraint, no wait on several intents, no push to the user.
- No view is read for a list: a view's cells are escaped and bounded; only the keys of the reviews and runs of a unit come from views (R16), and every text printed whole comes from `search` or `get`.
