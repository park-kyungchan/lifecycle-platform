# ap

The contract of each kept verb is its specification under `specs/ap/`; its section below is one line that routes there, and the parts of "One stage" and "Delivery" name the requirement ids that hold them.

| Verb | Form | Contract |
| --- | --- | --- |
| `version` | `ap version`, `ap --version`; `ap --help`, `ap <verb> --help` | `specs/ap/verbs.md` |
| `run` | `ap run < request.json` | `specs/ap/run.md`, `specs/ap/run-limits.md`, `specs/ap/run-object.md`, `specs/ap/policy.md` |
| `deliver` | `ap deliver [check] < request.json`, `ap deliver accepts --clone <dir> <commit>` | `specs/ap/deliver.md` |
| `request` | `ap request [--store <path>] [--text] < request.json` | `specs/ap/request.md` |
| `intent` | `ap intent [--store <path>] [--text] < request.json`, `ap intent check-design [--strict] <absolute path>` | `specs/ap/intent.md` |
| `status` | `ap status`, `ap status <key> [--requests \| --full]`, `--brief [<intent>] [--directory <path>]`, `--all`, `--sql-brief`, `--wait <intent>` (units, findings and merges), `--wait --pr <n>`, `--indicators`, `--quota` | `specs/ap/status.md` |
| `explain` | `ap explain [--here] <rule \| refusal code \| name>` | `specs/ap/explain.md` |
| `policy` | `ap policy check [<file>]`, `ap policy guard --base <file> --head <file> [--request <key>]... [--eval-run <key>]... [--verify-store] [--store <path>]` | `specs/ap/policy.md` R12 to R16, R25, R26 |
| `watch` | `ap watch [--read-settings \| --record-login --totp-file <path> [--replace]]` | `specs/ap/watch.md` |
| `check` | `ap check <dir> [--timeout <seconds>] [--reason <text>] [--no-wait] [--here] [-- <command> [<arg>...]]` | `specs/ap/check.md` |
| `measure` | `ap measure sessions [--since <YYYY-MM-DD>]`, `ap measure routing [--day <YYYY-MM-DD>]` | `specs/ap/measure.md` |
| `routing` | `ap routing [--store <path>] [--text]` | `specs/ap/routing.md` |
| `door` | `ap door <socket>` | `specs/ap/door.md` |
| `gate` | `ap gate < request.json` | `specs/ap/gate.md`, section "The gate" |
| `merge` | `ap merge request\|run\|status\|withdraw\|approve\|break-glass` | `specs/ap/merge.md`, section "The merge train" |
| `review` | `ap review <start\|close\|revoke\|reap> < request.json` | `specs/ap/review.md`, section "One review" |

`ap --version` (and `ap version`) prints one line `ap <Cargo package version> <40-hex commit>[-dirty]`, or `unknown` for the commit when Git was unavailable at build time (`specs/ap/verbs.md` R3).
The install of `ap` is `ap deliver` (`specs/ap/deliver.md`; the timer `ap-deliver.timer`). `scripts/install-ap.sh` is the step it calls, run by hand only for the repairs `deploy/README.md` names: `check` compares the installed binary (`AP_INSTALL_DIR`, default `/usr/local/bin`) with `origin/main`, `install <expected commit>` builds from a detached worktree of that exact commit, a new directory of mode 0700 under the build base `AP_INSTALL_BUILD_DIR` (default `/var/lib/agent-platform/build`, never under `/tmp` or `$TMPDIR`, so no other local account can give Cargo a `.cargo/config.toml`), and installs it after verifying the staged and installed `--version` report exactly that commit, and `rollback <before-file>` restores a backup.
For `install`, `origin/main` means the local ref, so run `git fetch` first; the previous binary is backed up as `ap.before-<first 7 hex of its sha256>` in `AP_BACKUP_DIR` (default `/var/lib/agent-platform/install`), and `rollback` accepts only that name in that directory and prints the restored version (or `no_version_output`). The script lock is `AP_INSTALL_LOCK` (default `/run/lock/ap-install.lock`). `install` creates an absent build base and its missing parents with mode 0700; it refuses `build_dir_unsafe@install-ap.sh:<line>: <component>` when the base is not absolute or a component from `/` to the base (read as it stands, never through a link) is a symbolic link, not a directory, owned by neither root nor the running user, or writable by group or other (a sticky directory such as `/tmp` counts), naming the deepest such component, and `build_dir_unusable` when the base cannot be created or cleared. Under `AP_INSTALL_LOCK` it removes every entry of the base (the worktree of an install killed before its cleanup), so a run by hand with the default base uses the default lock or stops the timer first (`deploy/README.md`).

## The older verbs

`ap --help`, `-h` and `ap help`, `ap <verb> --help` (and `ap request help`), `ap version` and `--version`, and the refusal of an argument list that reaches no verb (the earlier installer's `install`, `doctor` and `render` among them): `specs/ap/verbs.md` R1 to R5.

`ap gate` waits on required checks ("The gate"), and `ap review start`, `close`, `revoke` and `reap` record, revoke or reap a review ("One review").

## One stage

`ap run < request.json`: `specs/ap/run.md` (the request R1 to R6, the refusals before any effect R7 to R10, the run and its record R11 to R29), with `specs/ap/run-limits.md`, `specs/ap/run-object.md` and `specs/ap/policy.md`. The record, the stream and the error file are mode 0600 (R11). A request with `host` `pc` reads the store's active holds before the ping: one whose subject is host `pc` gives `host_reason` `pc_held`, and a read that fails gives `pc_hold_unread` (R58); reviewers then run here (R62), while an author (`implementer` or `fixer`) never runs here and ends `failed` with `host` `pc` and that `host_reason` (R84). When a look's launch on the PC ends other than `ok` and the launch here follows (R62), what the PC's launch wrote is kept as `<out>.pc.stream.jsonl` and `<out>.pc.err`, mode 0600, and its attempt names them in `evidence` (R83). Where the PC's side renews a Claude sign-in near or past its end (the probe, and the launch), it makes one `claude --print --model haiku` call of one word in a scratch directory under the account's configuration directory, bounded to 30 seconds and its output discarded, since the installed CLI's `claude auth status` leaves a token past its end as it was; the placement decides `pc_signed_out` on the end read after it (R85). An implementer or a fixer with `host` `pc` (R84) needs a `cwd` with nothing to commit; on the PC its work comes back as one binary patch of at most 8 MiB that `ap run` screens and then applies to the working tree uncommitted (`patch` in the record): a patch that makes a symbolic link or a submodule, or touches a guarded path (such as `.git`, `.claude`, `.mcp.json`, `.gitignore` or `.gitattributes`; the whole list is in R84) or an ignored path, is refused whole. A launch, a bound, a screen or an apply that fails leaves `cwd` as it was and never runs the stage here (`host` `pc`, `host_reason` `pc_lost`, `patch_reason` one of R84's). Work that was cut on the PC is not lost (R88): whatever ended the launch, a changed tree comes back as `<out>.patch`, never applied, and the record's `patch` names it with `applied` false and the launch's `state`; while the PC does not answer the reason is `pc_patch_waiting`, and the next `ap run` that reaches the PC fetches it for that earlier record (`pc_patch_late`, or `pc_patch_lost` when the tree no longer stands). Every such patch passes the same screen first: a refused one is kept as evidence with `patch_reason` `pc_patch_unsafe`, and is never applied nor fetched again. The verdict is of one commit, which `patch` names as `screened_head`: a kept patch is screened again, by the rules of R84 and against the `HEAD` of that day, before anyone uses it. A late patch whose record is gone or is another launch's changes no record: it is kept as `<out>.<nonce>.patch`, unscreened, and standard error says so. `runtime: "agy"` (the Antigravity CLI) runs every stage role (`reviewer`, `implementer`, `fixer`): `HOME` is the stage's own home, so `ap run` adds `RUSTUP_HOME` and `GIT_CONFIG_GLOBAL` from the passwd home, and `GH_CONFIG_DIR` only to a stage whose `limits.show` names `~/.config/gh`, each unless the request's `env` names it (R49); it takes no `next_accounts`. `runtime: "codex"` (the Codex CLI, `codex exec`, `specs/ap/run.md` R65 to R69) runs fresh local `reviewer`, `implementer` and `fixer` stages under `limits` with `bypassPermissions`, `effort` in `low|medium|high`, a single account, stdin prompt and `CODEX_HOME` set to its fresh home.

### A stage with limits

`specs/ap/run-limits.md` R1 to R20: no stage runs without `limits` (a request without them is refused `limits_required`, R1); they hold a Claude, `agy` or `codex` stage (reviewer, implementer or fixer,) under allow-list `bwrap` to its home of the launch, one scratch directory (`tmp/`, `target/`, `fixtures/` with `CHECK_FIXTURE_BASE`) and the paths its request names (`write`, `over`, `read_only`, R1, R5, R11), binds host skills (`/root/.agents/skills`), reference corpus (`<AP_WORKSPACE_ROOT>/external/reference-docs`) and optional offline Bun cache (`AP_BUN_CACHE` / `/var/lib/agent-platform/bun-cache`, exporting `BUN_INSTALL_CACHE_DIR`) read-only when present, and hides the host's credential, secret (`~/.ssh`, `~/.gnupg`, `~/.google_authenticator`, `~/.gemini`, `~/.codex`, `/etc/agent-platform/credentials`, `private/`) and socket paths from it but the one `show` names (R10; the record's `limits.hidden`). A scratch path below a link is refused (R2). Every such stage has the door (`specs/ap/run-limits.md` R13). The account is hidden from the stage but for that home, `<account>/homes/<session>`, which holds a sign-in without the refresh token, renewed by `ap run`, the account's `CLAUDE.md`, and host skills read-only (`specs/ap/run-limits.md` R14, R15); an `agy` stage sees of its account its own home (`<account>/homes/<uuid>`), of its account's `.gemini` only `AGENTS.md` and `GEMINI.md` read-only when present as regular files, a derived scoped token without `refresh_token` (never binding raw host `/root/.gemini`), and host skills read-only at `.gemini/config/skills`, no sibling home (R5, R14). Its names are `daily-cloudcode-pa.googleapis.com`, `www.googleapis.com`, `oauth2.googleapis.com` and `aicode.googleapis.com`, with the build hosts for an implementer and a fixer (R18). A Codex stage sees of its account only its fresh home (`<account>/homes/<uuid>`) and its derived `auth.json` with `tokens.refresh_token` set to `""` (`specs/ap/run.md` R67), and reaches `chatgpt.com` and `api.openai.com` plus the build hosts (`CODEX_BUILD`) for implementer and fixer stages (R18). The stage's network is an allow-list by name through the proxy of `ap run` (`specs/ap/run-limits.md` R17 to R20), each request a line of `AP_EGRESS_LOG` (default `/var/lib/agent-platform/egress.jsonl`).

### A stage on the API credit

`specs/ap/run.md` R54 to R56 and `specs/ap/policy.md` R17, R18: the host's policy may carry the member `api_key_accounts`, 1 to 5 entries from an account directory to a key file directly under `/etc/agent-platform/credentials/` (never `api.key_file`, which `ap policy check` refuses, reader `models`). A Claude launch whose account is such a directory, with or without `limits`, is a key launch: before it, and before its home is made, `ap run` reads the key file through the port by the rule of `specs/ap/api.md` R4, refuses a key equal to `api.key_file`'s bytes (`auth_fault` `batch_key`) and an account that holds a `.credentials.json` (`sign_in_present`), and otherwise hands the key to the CLI only as `ANTHROPIC_API_KEY` in the launch's process environment (no argument, `--settings` text, `systemd-run` word, file, record or stream of `ap` holds it), derives and binds no sign-in and calls no `claude auth status`. A refused key launch ends `failed`, `unmet` `launch`, nothing launched. The record of a Claude stage and each entry of its `attempts` hold `auth` (`api_key` or `account`) and `auth_fault`. A policy without the member launches as before. The Lead's switch to the credit for a window, and back: point the policy's `accounts` and `reviews.account` at a key account (an account directory of its own, whose `CLAUDE.md` is linked to the Lead's) and name it in `api_key_accounts`; to end it, put them back and remove the member (`ap policy check` after each edit).

### A stage of a unit or an intent

`specs/ap/run-object.md` R1 to R16 (`close_run` carries `duration_seconds` from the record's RFC 3339 timestamps, R9 and R14).

### Closing an orphan run object

`specs/ap/run-object.md` R14.

### A typed answer

`specs/ap/run.md` R30 to R33.

### A stage on the Antigravity CLI

`specs/ap/run.md` R47 to R52.

### A reviewer stage on the Codex CLI

`specs/ap/run.md` R65 to R69.

## The gate

`ap gate < request.json` waits on ONE pull request's head until its required checks are done, and the automatic review too when the request names its reviewer, and prints one JSON answer on stdout. It reads GitHub through `gh api` (with the stage token the policy names for the repository, else the caller's `gh` login; the answer's `credential` says which) and decides nothing a person decides: it resolves no thread, posts no status, merges nothing and calls no store. Its only writes are `gh pr ready` on a draft (once) and the one toggle below.

The request: `repository` (`owner/name`), `pull_request` (number), optional `head` (40 hex: the head the caller expects), `autoreview` (the login of an automatic reviewer whose comment carries the marker, for example `chatgpt-codex-connector[bot]`; absent or `false`, the default since 2026-11-17: no automatic reviewer is waited for, because the review of a unit is its `verifier` stage), `check_minutes` (default 90) and `autoreview_minutes` (default 40), each 1 to 1440. Another member, or a malformed one, refuses `invalid_input` with exit 2 before any read: `{"error":{"code","field","detail"}}` on stderr.

It reads every 30 seconds. The head it waits on is the one GitHub reports at the first reading. In order:
1. Merged or closed (at any reading) ends `merged` or `closed`. A caller's `head` that differs from GitHub's ends `head_differs` (`expected` names the caller's). A head that moves later ends `head_moved` (`head_now`). A draft is marked ready once; a failed mark ends `ready_failed`.
2. The required check, judged at every reading, also while the gate waits for the review: the job `rust` of the newest workflow run of the event `pull_request` on the head, read from the Actions API (`specs/ap/gate.md` R5, R6; a run started by hand is no evidence, `specs/ap/merge.md` R7), over every page (a reading that could not be completed is no reading). Only a run of the pull request's own branch in the repository itself counts, and only a job of the run's present attempt (R9, R11). When another pull request of the branch may have made the newest run, the gate ends `check_failed` at once: `failed_check` has the state `AMBIGUOUS`, the `cause` `other_pull_request`, the numbers in `pull_requests` and a `hint` (close them, then push a new commit; R10). No other job and no commit status is judged: `lead-review` is the output of the Lead's accept, so a revoked or pending acceptance never blocks the gate. A job that completed with any conclusion but `SUCCESS` or `SKIPPED` ends `check_failed` with `failed_check: {name, state, run}` — except when `conclusion` is `FAILURE` on a workflow run whose required job has `steps: []` (inspected via REST `repos/{repo}/actions/runs/{id}/jobs`), which ends `check_not_started` with `failed_check` and `run_id`. None yet, or one pending, waits; at the bound of the phase (`check_minutes`, or `autoreview_minutes` once the review wait began) it ends `check_timeout`. A repository without a required check ends `check_timeout`.
3. The automatic review (only when `autoreview` names a login; skipped when it is absent or `false`): the marker `codex-review-state:v1 {…}` counts only in a comment of that login (a bot's GraphQL login gets `[bot]`, so a user of the same name does not count); the last such comment's `code_review` is read, from the last occurrence in that comment that parses. The marker is looked for in the last 100 comments. When the checks have passed and it names another commit (or none), the gate marks the pull request draft and ready ONCE, because a push to a ready pull request is not reviewed; not when the gate itself just marked a draft ready. It ends `passed` when `commit_sha` is the head and `status` is `completed`, and also at `autoreview_minutes`: the time limit passing is not a failure, `autoreview.state` says `timeout`.

The answer: `end`, `repository`, `pull_request`, `head`, `credential` (`token` or `host`, `specs/ap/gate.md` R7), `marked_ready`, `checks` (`[{name, state, run}]`: the judged entry, then the status `lead-review` with its state, null when it could not be read, and `judged: false` when the head has one), `autoreview` (`login`, `state`: `completed`, `timeout`, `waiting` when the gate ended before it, or `off`; `commit`, `has_unresolved_findings` as the marker says, `toggled`, `threads_on_head`: the number of review threads, resolved or not, whose first comment is the automatic reviewer's and was made on the head commit (the comment's `originalCommit`); `null` when the threads could not be read or no reviewer is named), `threads` (every unresolved review thread: `id`, `path`, `line`, `author`, `answered`: its last comment is not the automatic reviewer's, `comments`: its number of comments; `null` when it could not be read), and `failed_check`, `expected`, `head_now`, `left_draft` (a toggle whose ready mark failed three times) or `unreadable` with their ends. `answered` is true for every thread when no reviewer is named. `passed` with exit 0 also covers a review that reached its time limit and a review with unresolved findings: the caller reads `autoreview.state`, `has_unresolved_findings`, `threads_on_head` and `threads`: the marker's flag does not change when a person answers and resolves a thread, the threads do. `ap gate` decides nothing of this and writes nothing more. Exit by end: 0 `passed`; 10 `merged`, `closed`, `head_differs`, `head_moved`; 11 `check_failed`, `check_not_started`, `check_timeout`; 12 `ready_failed`, `github_unreadable` (`unreadable` names the cause: `not_found`, `no_login`, `gh_not_started` or `forbidden`, a read that GitHub refuses the credential, end at the first reading; `no_answer` when a reading still failed at the bound of the phase; `detail` holds what `gh` said, redacted).

## One review

`ap review start|close|revoke|reap` reads one JSON object on stdin and writes
one JSON answer; a refusal is `{"error":{"code","field","detail"}}` on stderr with exit 3.
Every path is absolute. Optional `store` forwards `--store` to every `ont` call.
The review object owns the verdict; `lead-review` is a derived commit status.
The rulesets of the three platform repositories require it beside `rust`.

`start` reads and hashes a regular prompt file below `/root/workspace/work/`.
With a pull request, it checks that the request is open at exactly `head`.
Each optional run must exist, belong to the task and occur once. It applies
`start_review` with a stable request id based on task key, kind, head and prompt
hash, returning `status: started`, `outcome: applied`, the complete `review` id
and `prompt_sha256`. Optional integer `attempt` (2 to 99) appends a newline and
that number to the digest input; omit it for the first attempt. A repeated request
reads the review and returns `outcome: already_applied` only while it is running.
A closed review is refused with `review_already_closed`; retry with a new `attempt`.
A pull request without a unit that has 3 packet reviews with the verdict `repair` (revoked ones count) takes a new
review only when `again` names a current order, decision or answer of the user said after the newest of them (routed
to the request's `intent` when it has one), else `review_round_cap`, before GitHub is read (`specs/ap/review.md` R7).
It does not launch a reviewer. On `work@33`, `start` writes `family` from `model` (omitting `runtime`, which the request does not carry) (`specs/ap/review.md` R5). `start` also takes `author_family` and, for a same-family look the owner has named, `owner_word`; `owner_word` needs a `pull_request` and no `unit`. A `packet` that names a repository but no pull request (a look at a head that has landed) needs `author_family` and a model of another family; no word opens it (`specs/ap/review.md` R6, R14). Example stdin for `ap review start`:

```json
{"task_dir":"/root/workspace/work/example","kind":"packet","head":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","base":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","repository":"owner/repo","pull_request":12,"runs":[{"object_type":"worker_run","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":"run-key"}],"model":"reviewer-model","effort":"high","prompt":"/root/workspace/work/example/prompt.md"}
```

`close` takes `review` as either a complete review id or a plain review key
(`specs/ap/review.md` R12). It reads a regular report file below the work root,
at most 1 MiB. Its first line must be exactly `Verdict: accept` or `Verdict: repair`.
It hashes the bytes, copies them to the immutable content-addressed path
`/var/lib/agent-platform/reviews/kept/<report_sha256>.md` (`specs/ap/review.md` R11),
and applies `close_unit_review` with that kept path so later edits to the source
file cannot break `ap deliver`; a repair report must name a `<path>:<line>` location
after its second line (`specs/ap/review.md` R8); optional `account` and `session`
are recorded. Alternatively, supply `verdict: abandoned` with no report. The answer
contains `status: closed`, `verdict` and `report_sha256` (null for abandoned). The
stable close request id hashes the review key and report hash (`abandoned` without a
report). Example stdin for `ap review close`:

```json
{"review":{"object_type":"review","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":"review-key"},"report":"/root/workspace/work/example/report.md","account":"b","session":"reviewer-session"}
```

`revoke` reads a review with a repository and head. When its `status` is
`closed` it applies `revoke_review` with the reason, under the request id
`rv-revoke-` and the first 40 hex of the SHA-256 of the review's key, the same
for every revoke of that review; a refusal or a failure of the store ends the
command with `store_refused` or `store_answer_unreadable` and nothing is posted.
When the `status` already is `revoked` it applies nothing. Only then does it post
`lead-review=failure` with `revoked: <reason>`. The object changes before the
status, because the store is what a later reader asks: `start_install` and other readers read `status: closed`, so a revoked review is not found
again, while a status alone would be overwritten by the next `success`. A crash
between the two leaves a revoked object and no posted failure; the repeated
command finds `revoked` and posts it. A running review is not changed. The
reason must contain text and fit within 100 UTF-8 bytes. It returns
`status: revoked` and `head`. Example stdin for `ap review revoke`:

```json
{"review":{"object_type":"review","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":"review-key"},"reason":"Report missed a changed path"}
```

`reap` searches `review` objects with `status: running` and closes each one whose
`started_at` is at least `older_than_seconds` (optional positive integer, default
`7200`) before the wall clock with `verdict: abandoned` (carrying its `unit` when
present), returning `status: reaped`, `abandoned` (reaped keys) and `kept` (count
of fresher running reviews) (`specs/ap/review.md` R12).

Refusals (local checks precede writes and status posts):

- `invalid_input`: malformed object, id, path, run list, reason or explicit verdict; field identifies the member.
- `review_prompt_unreadable`: prompt is not a readable regular file below the work root.
- `review_head_differs`: pull request is closed or has another head.
- `review_run_unknown`: a start run cannot be read as the exact current object.
- `review_run_of_other_task`: a run supplied to `start` belongs to another task.
- `review_already_closed`: `start` repeated after its review closed; repeat with a new `attempt`.
- `store_refused`: the store refused an attempted action; detail carries its codes; no retry occurs.
- `review_report_unreadable`: close report is unreadable, outside the work root or larger than 1 MiB.
- `review_report_lacks_verdict`: the report's first line is not one of the two exact verdict lines.
- `review_report_lacks_finding`: a `Verdict: repair` report has no `<path>:<line>` location after its second line; close the review with `verdict: abandoned` instead.
- `review_not_accepting`: required review state or evidence is absent; detail names the first failing member.
- `store_review_unreadable`: the exact review's current observation cannot be read.
- `store_answer_unreadable`: an action reply is malformed or does not confirm the expected create.
- `process_failed`: an external command failed or returned unreadable Git output; no automatic retry occurs. A failure of the port's one call of a program (`ont`, `gh`, `git`, every other) carries the `detail` `{"cause", "ms", "bound_ms"}`: `cause` is `spawn` (not started), `stdin` (writing the input failed or passed the bound), `timeout` (still running at the bound, killed), `output_too_large` (an output passed its limit, 8 MiB for `ont`'s standard output and 1 MiB otherwise; the member `stream` is then `stdout` or `stderr`) or `output_read` (an output was not read to its end within the bound); `ms` is the time from the start of the call to the failure. No argument word, input, output or environment value enters it.
- `io_error`: stdin or the caller's working directory cannot be read.
- `input_too_large`: stdin exceeds 1 MiB.
- `usage`: exactly one supported verb is required.

## One request

`ap request [--store <path>] [--text] < request.json`: `specs/ap/request.md`.

## One intent

`ap intent [--store <path>] [--text] < request.json`: `specs/ap/intent.md`. The op `draft` adds a criterion `First use: ...` when none of the given ones begins so (R30), and `retire` is refused `findings_left`, with the keys, while an open or planned finding hangs on the intent (R31). `confirm` is refused `no_criterion` while the first use is the only criterion that is not waived (R32). The op `design` names an intent's design record by its absolute path (`name_design`); for an intent of the lane `objective` (a unit of that lane, or no unit yet) it first reads the file and refuses, with nothing applied, a design without a section `## Ontology` (`design_ontology_missing`) or whose section is neither the one line `none: <reason>` nor a table with the header `| Decision | Data | Logic | Action | Security | Answered by |` and at least one row whose `Answered by` is a store call (`ap status`, `ont fn <name>`, `ont render <view>`, `ont search <type>`) or `gap <unit key>` (`design_ontology_malformed`, detail the first bad line); a file it cannot read is `design_unreadable`. The check reads form alone, calls no model, and runs only at `design`: a design named before is not checked again; a plan review still reads the record (R25). `ap intent check-design [--strict] <absolute path>` is the same check plus the structured null-hypothesis check, read-only, by its argument alone: no standard input, no store, no write; `{"status":"ok","path","ontology":"table"|"none","rows","null_hypothesis":{"ok","code",...},"warnings":[...]}` and exit 0 (default warns on missing/malformed `## Null Hypothesis` / `## Alternatives`; `--strict` exits 2 with `design_null_hypothesis_*`), or `{"status":"<code>","field","detail"}` and exit 2 (R26).

## The status

`ap status`, the first command of a session, prints the current `00.` first rules whole in at most 3,072 bytes (listing omitted keys under `rules not shown:` on overflow) ahead of at most 2,048 bytes (from `sql_front_door` plus stopped/accepted/owed units while the function omits them, or searches on a store without it) holding the next step of each open intent (those of the task directory first), what waits for the owner, what is broken, the active holds, the last delivery and what was left out (5,120 bytes in all; every active hold has its line, so many holds can take it past that); `ap status --brief [--directory <absolute path>]` is the same. `ap status <key>` is one intent or unit, `ap status --brief <intent>` one intent in at most 40 lines, `ap status --all [--text]` everything that is open. `ap status --wait <intent>` and `ap status --wait --pr <n>` return when there is something to do, and `ap status --indicators [<intent>] [--text]` measures the merged units. When the store does not answer, each says in one line what may still be done: `specs/ap/status.md`.

`ap status --sql-brief [--text] [--store <path>]`: calls `sql_work_brief`, `sql_route_model` (`risk_tier: "high"`), `sql_write_set_overlap` and `sql_next_units` under role `watch` for a deterministic pre-turn context packet (`next_units` is the queue of ready units with a repository, each `start_now` or `wait` with its constraint and blocker, schema version 43, null on a store without the function; `--text` prints each as a `next` line; `write_set_overlaps` keeps the first shared pattern per overlapping pair of units across different intents, with both units' states, `state` and `other_state`; the function reads draft, ready, running, accepted and stopped units and returns at most 50 rows, rows past 50 are not listed; schema version 38; a row whose pattern is a `shared_docs` path of the policy, `specs/ap/policy.md` R24, is left out by `ap`).

`ap status --quota [--text]`: what each configured account has left. One reading, at most two minutes old, serves the routes, the hourly feed, the scripts and the user's pane from `/var/lib/agent-platform/usage.json`; an older one is read again (AGY and Codex through their CLIs, Claude from Anthropic's usage endpoint, all at once), and one that cannot be read again is named `stale` with its age. `--text` is the short form for an agent: used and left percent, the time to the reset, and whether the present pace reaches the limit before the reset. A window whose reset time has passed is dropped, and an account left without one reads `unavailable` with reason `reset_passed` (`specs/ap/status.md` R55 to R57 and R60).

## The explanation

`ap explain [--here] <rule | refusal code | name>`: the words of a rule (`deliver R83`), where a refusal code is raised and what to do next (`check_not_passed`), or a name of the store with its parameters and one example (`set_hold`), in at most 1.5 KB from the installed commit in Git; `--here` reads `HEAD` of the working directory. A refusal names the command in its member `explain`: `specs/ap/explain.md`.

## The CPU quota

`ap quota`: `specs/ap/quota.md`; the timer and its install are in `deploy/README.md`, "The CPU quota".

## The watch

`ap watch [--read-settings | --feed-quota | --record-login --totp-file <path> [--replace]]`: `specs/ap/watch.md`; the timers, their install, the record of the login reading and the undo are in `deploy/README.md`, "The watch". `--feed-quota` reads live and observed account quota under `quota.lock` and updates `quota-agy`, `quota-codex` and `quota-claude` `credit_pool` rows via one `ont action batch` (`specs/ap/watch.md` R39); each row's `notes` lists every pool and window of every readable account of its runtime, by account label, so the hourly history records which account had more left. It also writes the weekly windows under 20 percent left to `quota-weekly.json`, from which the detector `accounts` opens `quota low <runtime> <account>` (`specs/ap/watch.md` R40). The `checks` detector also monitors expiry of fine-grained stage tokens configured under `units.github.stage_tokens` (`specs/ap/watch.md` R37), passing `GH_TOKEN` only in the child environment of `gh api --include /rate_limit` and alerting within 14 days without recording token bytes. It also reads one `ont search` of `trunk` per pass and opens `trunk missing <repository>` for each repository of the policy's `repositories` that has no `trunk` object (`specs/ap/watch.md` R49); it declares none. The detector `storage`, after `drift`, reads the newest line of the storage check's record (`/var/lib/agent-platform/storage-check.jsonl`, or the absolute path of the policy's `measure.storage_check`) and opens one finding `stage3 <metric> <target>` (severity `act`) per met ADR-001 Stage 3 trigger, sees it again while it stays met and closes it when it is no longer met; a line older than 48 hours, or one it cannot read, makes the detector `unreadable` (`specs/ap/watch.md` R52). The `services` detector also reports the lateness of `ap-pg-dump.timer` once installed (R11).

## Delivery

`ap deliver [check] < request.json` and `ap deliver accepts --clone <dir> <commit>`: `specs/ap/deliver.md`. With `accepts`, runs the pinned merge-tree test (R10, R75; `crates/ap/src/accept.rs`) for one commit of `<dir>` and prints `{"commit","tree"}` without reading stdin, the store, or any lock. "What a Lead does after each end" is the part of that title in `specs/ap/deliver.md`, and steps 1 to 12 of a call are its ids R20 to R31 (step 1 R20, step 2 R21, step 3 R22, step 4 R23, step 5 R24, step 6 R25 with R75 and the timer's limits R32, step 7 R26, step 8 R27, step 9 R28, step 10 R29, step 11 R30, step 12 R31, and installed-merge marking R76 via `mark_merge_installed`); a Lead's rollback is R33. After the configuration step and before the checkouts, a call that ends `installed` or `current` (and a rollback that ends `installed`) installs `scripts/ap-batch-claude` and `scripts/ap-batch-vertex` of the delivered commit beside `ap` (`AP_INSTALL_DIR`, under `AP_INSTALL_LOCK`), by R49's rule for one file, and records them as `scripts` (R77 to R79; `ap-batch-vertex describe` by `PATH`).

### The engine and the schema

`specs/ap/deliver.md` R37 to R46; the schema step (R44) plans a higher `ontology/work.schema.json` via `ont schema plan` before backup or marker, passing `--accepted-by <key>` to `ont schema install` for a breaking plan with no uncovered changes when accepted by explicit request `by` or by Lead-approved units (`approved_by == "lead"`, `approved_head == second parent`) on every schema-changing merge commit in `from..tip` (recording `breaking`, `plan_sha256` and `accepted_by` in `last.json`); the contract of `ontology/migrate` is in its Interface, and what a Lead does with `engine` is in its part "What a Lead does after each end".

## Routes

`ap route index [--directory <dir>] [--store <path>] [--prune] [--repository <owner/name>]... [--instructions <dir>]`, and `ap` with no argument and `ONT_FN_NAME=route`, the program of the store's function `route` (`ont fn route`): `specs/ap/route.md`. The objects `section` and `component` and the function are those of schema version 14 (`ontology/README.md` history in Git; retired in schema version 29, verb `route` retired per `specs/ap/verbs.md` R4); the timer, its install and the undo are in `deploy/README.md`, "Routes".

## Resources

`ap resource [--directory <dir>] [--store <path>]`, and `ap` with no argument and `ONT_FN_NAME=capacity` or `ONT_FN_NAME=gate`, the programs of the store's functions `capacity` and `gate` (`ont fn capacity`, `ont fn gate`): `specs/ap/resource.md`. The objects `host`, `account`, `host_sample` and `check`, their actions and sources and the two functions are those of schema version 17 (`host` and `account` stay live in `ontology/work.schema.json`; `host_sample`, `check`, `capacity` and `gate` were retired in schema version 29 and verb `resource` in `specs/ap/verbs.md` R4; history in Git). The unit files `deploy/ap-resource.service` and `deploy/ap-resource.timer` (every five minutes, at two past) are installed and the timer enabled by `ap deliver`. A pass is read with `systemctl status ap-resource.service` and `journalctl -u ap-resource.service -n 20` (its last line is the answer of `specs/ap/resource.md` R9, its `failed` the steps that did not hold) and `ls -l /var/lib/agent-platform/resource`; the undo is `systemctl disable --now ap-resource.timer`, after which the hosts' `observed_at` ages and `capacity` answers every host `stale` within ten minutes. The Lead reads `ont fn capacity` before it makes units ready or changes `work.slots`, and `ont fn gate` with `since` for the slots procedure; a `gate` that ends `function_timeout` (the read of the indicators grows with the merged units) is asked again with `intent`, which reads the units of that intent alone. An allowance no run reports is recorded by the Lead with the action `state_allowance`, naming the user's request that states it.

## Clauses

`ap clause index [--directory <dir>] [--store <path>] [--prune] [--repository <owner/name>]...`, and `ap` with no argument and `ONT_FN_NAME=clause`, the program of the store's function `clause` (`ont fn clause`, served through a stage's door as `ap fn clause`): `specs/ap/clause.md`. The object `clause`, its source, the function and the unit's `clauses`, `wave` and `page_digest` are those of schema version 16 (the `unit` properties `wave` and `page_digest` stay live in `ontology/work.schema.json`; `clause` was retired in schema version 29 and verb `clause` in `specs/ap/verbs.md` R4; history in Git). The unit files `deploy/ap-clause.service` and `deploy/ap-clause.timer` (every ten minutes, five after the route index) are installed and the timer enabled by `ap deliver`. A run is read with `systemctl status ap-clause.service`, `journalctl -u ap-clause.service -n 20` (its last line is the answer of `specs/ap/clause.md` R6) and `ls -l /var/lib/agent-platform/clause`; the undo is `systemctl disable --now ap-clause.timer`, after which the records turn stale within an hour and the function answers `stale`.

## The policy check

`ap policy check [<file>]`: `specs/ap/policy.md` R12 to R16. Its reader `routing` reads `routing` (`specs/ap/policy.md` R21); `quota_routing` reads optional `quota_routing` (`specs/ap/policy.md` R22) for zero-token quota-aware dynamic model and account selection.

After `merge` come the readers `roles`, `ontology` and `scheduling` (`specs/ap/policy.md` R25): the optional members of the lead roles (`context_window`, `compact_at`, `denied_tools`, `limits`, `effort`, `models`), of the models qualified for a schema decision (`ontology.qualified`) and of the models a Lead starts on (`scheduling.lead_preference`, `claude` or `agy` only), each list of `[cli, model]` pairs held to `models.allowed` and `models.never`. `ap policy guard` (`specs/ap/policy.md` R26) compares the guarded model lists of two policy files (`models.allowed`, `models.never`, `routing.map`, `quota_routing.tiers`, `reviews.models`; and the qualification lists `ontology.qualified`, `roles.<role>.models`): a change needs an owner request (`--request act-rq-...`, with `--verify-store` a current, verified request of the owner's word in the store), and a change of a qualification list also an eval run (`--eval-run`), else `model_list_requires_owner_request` or `qualification_requires_eval_run`, exit 2. The same rule runs in `./check` (`ci/check-policy-model-lists.py --git`, R27) and in `host/scripts/install-etc.sh` before a write (R28).

## The API credit

`ap api batch <job> --requests <file> --out <dir> [--queue standard|soak] [--store <path>]`, and `ap` with no argument and `ONT_FN_NAME=api_spend`, the program of the store's function `api_spend` (`ont fn api_spend`): `specs/ap/api.md`. A batch is a `run` of role `batch` with its `job`, `reserved_usd_micros` and `settled_usd_micros`, and the function is that of schema version 18 (the `run` properties `job`, `reserved_usd_micros` and `settled_usd_micros` stay live in `ontology/work.schema.json`; `api_spend` was retired in schema version 29 and verb `api` in `specs/ap/verbs.md` R4; history in Git). The policy's member `api` names the key file, the stops of the two queues, the day's cap and the jobs with their caps, models and bounds; the prices are the rows of `evals/prices.tsv` of the commit `ap` was built from, at half (the batch price). The key file holds the bare key on one line, owned by root with mode 0600; `ap` reads it only after it has examined it, and the key reaches `curl` only through a header file in a directory of its own, mode 0700, under the run directory (`/run/agent-platform`, or `AP_API_RUN`), removed when the call ends. The run directory also holds `api.lock`, which one call holds from its read of the spend to its reservation. A run left `running` (an uncertain submit, a poll that timed out, a failed close) counts at its reservation until it is closed by hand.

## One check

`ap check <dir> [--timeout <seconds>] [--reason <text>] [--no-wait] [--here] [-- <command> [<arg>...]]`: `specs/ap/check.md`. It runs `./check`, or the given command without a shell, for the worktree `<dir>`: on the local PC when the policy file names it in `hosts.pc` and the PC answers, is not busy and has at least `min_available_mb` (default 2,048) MB available, the smaller of its Linux's `MemAvailable` and Windows' free memory. A PC that answers and cannot take the call yet is waited for within a bound; then the cloud host is asked (respecting active holds on both `pc` and `cloud`). When no worker takes the call under a policy with `hosts.pc` and without `--here`, a whole check (`./check`, `./check --jobs <N>`, `./check all`, or `./check test` without `--shard`) does not run here and ends with `host` `not_run` and exit 75; any other command runs in `<dir>` here (a command other than `./check` under the host's build lock), at the lowest CPU priority and giving way to a delivery (`specs/ap/check.md` R5, R44). `--here` and a host whose policy names no `hosts.pc` still run whole checks here at once. The output streams back, the exit status is the command's (124 at the timeout; 75 when not run because no worker took a whole check or `--no-wait` met a busy lock, R14), and one record line goes to `AP_CHECKS_LOG` (default `/var/lib/agent-platform/checks.jsonl`), with what the probe read of the PC and the lowest `MemAvailable` of its Linux while the command ran there. The command's environment, on either host, holds the cargo settings `./check` exports (`CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`), so that every cargo command shares `./check`'s artifacts; on the PC it also holds the marker `AP_CHECK_HOST=pc`, which `ap check` removes from a command it runs here (`specs/ap/check.md` R17). Every row holds `lock_wait_seconds`, the time a command run here waited for the host's build lock: `ap check` measures it for a command it locks itself and gives `./check` the file `AP_CHECK_LOCK_WAIT_FILE`, into which `./check`'s own lock block writes it (`specs/ap/check.md` R5, R15). Every row also holds `failed_tests`, the distinct names, in the order the output first reports them (at most 100, each at most 300 bytes), of the failed tests of the command's output as the unit driver reads a failed-test line (a Cargo line `test <name> ... FAILED`, a unittest line `FAIL: <id>` or `ERROR: <id>`, a script line `FAIL <name>`), read from the relayed output without changing it: `[]` when the command exited 0 or named none, null when the output was not read whole, the command did not start, or the row is a stage's report (`specs/ap/check.md` R15). Inside a stage with `limits` every call asks the stage's door, also under a policy without `hosts.pc` (`specs/ap/check.md` R20): the door refuses a stage's whole check (`./check`, `./check all`, `./check test`) without `--reason <text>` (`reason_required`, exit 2, nothing runs); a command the stage runs here after the door's `here` or refusal is reported back to the door (`checked`), which appends its row with `reported_by` `stage` (`specs/ap/door.md` R3). On the PC the tests of `crates/ap/tests/door.rs` that start the door return at their start with `door: skipped (pc)` on standard error, since no systemd is reachable there (`specs/ap/door.md`); this host and CI run them.

## The door

`ap fn <name> < request.json`, `ap hook pre-commit` (the script that stands for the host's Git hook in the view of an implementer's or a fixer's stage, which asks the door to run the host's hook outside the stage) and the door of a stage with `limits`: `specs/ap/door.md` R1 to R10. The door's record is the file `AP_DOOR_LOG` names (default `/var/lib/agent-platform/door.jsonl`).

## Measures

`ap measure sessions [--since <YYYY-MM-DD>] [--accounts <dir>]... [--work-root <dir>] [--platforms-root <dir>] [--stage-dir <dir>]... [--prices <file>] [--store <path>]`, and `ap` with no argument and `ONT_FN_NAME=cost`, `flow` or `share`, the programs of the store's functions `cost`, `flow` and `share` (`ont fn cost`): `specs/ap/measure.md` (its passes, its functions, and the timer's undo). A pass makes every session of this platform's agents and stages on this host (route `engineering`) a `run` with its list-price spend, refusals, reads and writes by UTC day: it measures the run `ap run` made for a stage (`measure_run`), records a session no `ap run` started as a closed run of `state` `session` (`record_session` carrying stage `end_state` and `duration_seconds` at `work@33`, holding back running stages without a store run up to `MAX_TIMEOUT`, and `extend_session`); it copies no CI run and no line of the check log into the store (`specs/ap/measure.md` R20); the Academy's directories are never opened without `AP_MEASURE_INCLUDE_ACADEMY=1`. The objects, actions and functions are those of `ontology/README.md` ("Live rules and engine limits", and versions 33 and 34). A second pass over the same records applies nothing new. The prices `evals/prices.tsv` carry alias rows for the short names `opus`, `sonnet` and `haiku`, equal to the rows of the ids the Claude CLI resolves them to, so a run that stores a short name is priced at list price; `ont fn cost`'s `unmeasured` also counts a started run that holds tokens and no spend in the window, or holds no token and took longer than 10 seconds. `cost`'s `until` is exclusive, and it reports cost and Lead context tokens per landed pull request (`specs/ap/measure.md` R10).

## Roles

Every apply of `ap` names its role, and the work schema's grants give each role what it applies and calls: `specs/ap/roles.md` (R1 to R6; the claims of each verb are R3, the services' `ONT_ROLE` R4, the roles file R5; its install is `specs/ap/deliver.md` R58 and R59). The steps of the first delivery are in `deploy/README.md`.

## Evolve

`ap evolve --target <path> --goal <reduce_cost|improve_accuracy|reduce_latency> --suite <runner_path> [--candidate <path>] [--max-iterations <1..5>] [--record] [--store <path>]`: `specs/ap/evolve.md`. Bounded baseline-vs-candidate evaluation runner enforcing a 1..=5 iteration cap (`iteration_cap_exceeded`), emitting a structured JSON Proposal (`accept` or `reject`, never accepting an accuracy regression), and optionally recording the outcome to the work store via `record_eval_run` under role `measure`.

## The merge train

`ap merge request|run|status|withdraw|approve|break-glass`: `specs/ap/merge.md`. `request` queues a reviewed pull-request head whose check `rust` passed on its present base via `request_merge` (else `check_not_passed`), with the intent of the accepting review (another given `intent`: `review_intent_differs`; R25), and starts `ap-merge.service` best-effort (`worker: started|not_started`); `run [--once]` serves each declared trunk once a pass under a lock file of its own (`/var/lib/agent-platform/merge.lock.<trunk key>`, or from `AP_MERGE_LOCK`; one thread a trunk; exit 0, 10 landed and not landed, 11 none landed, 12 a trunk's error), builds deterministic candidates via `accept::merge_tree_kept` and `git commit-tree` with the `Merge-Attempt` trailer, waits for required checks (`up_to_date` head check or `machine_merge` train branch check), applies `permit_landing`, lands without bypass or force push (with PR base re-sync and GH013 handling in `machine_merge`), reads back the branch before `close_merge`, applies `merge_unit`, starts `ap-deliver.service` best-effort, deletes the train branch, and recovers started merges across restarts; `status [--text]` prints the queue and why its first merge waits; `withdraw` and `approve` withdraw a queued merge or approve a guarded overlap closed `needs_approval`.

`ap merge break-glass < request.json` (`specs/ap/merge.md` R22) is the Lead's one recorded path to a `lead-review` without the train: it uses an owner word of the class `bypass_merge` that names exactly `<owner>/<name>#<n>@<head>`, posts the status `break-glass <word>` on that head after the `rust` check passed, and opens a finding that owes the head's cross-family review. It merges nothing. A failed post of the train opens a finding with the detector `lead_review_post_failed` (R23).
