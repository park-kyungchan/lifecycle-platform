# Read-only places of outbound effect IDs: `scripts/ap-effect-trace`

Purpose: show every place where an outbound ledger effect's ID stands in the session records on disk, and the last three messages of a person above the earliest place in that file.
Every output begins with: `Places where an id stands. They do not prove who acted.`

## Requirements

- R1: `scripts/ap-effect-trace` uses the Python standard library only and opens every ledger and session record read-only without creating any file (LINE SQLite uses `mode=ro` without `immutable=1` when both `-wal` and `-shm` exist;
  otherwise `mode=ro&immutable=1`, warning without failing if a non-empty `-wal` exists without `-shm`).
- R2: Reads three ledgers with defaults from their source code: phone broker journal (`/var/lib/phoneagent/state/phone-harness/approvals-log.jsonl`, never reading `approvals.json`), LINE gateway SQLite `outbound_messages` (`/var/lib/line-gateway/queue.sqlite`, selecting only `send_id`, `sent_at`, and `state`), and edu-ops attempts (`/var/lib/academy-gated-writes/attempts.jsonl`), each overridable by flag;
  each row ends as `sent`, `not_sent`, or `unknown` from the ledger alone;
  an absent or unreadable ledger is named in the closing lines while the other ledgers continue.
- R3: Discovers regular (non-symlink) session files changed since `--since` (minus 60 s skew) under Antigravity (`<home>/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript.jsonl` and `transcript_full.jsonl` as separate files, for `/root` and each `/root/.agy-accounts/*`) and Claude Code (`/root/.claude/projects/**/*.jsonl`);
  validates IDs against `^[0-9A-Za-z_-]{6,64}$`, never prints a rejected ID raw, and runs `grep -lF -a -Z -f - -- <paths>` in byte-bounded batches with all valid IDs at once, reading only matched files;
  if `grep` fails or is missing, reports the failure, never prints `not found`, and exits 3.
- R4: Scans every line of every matched file without filtering by line type, age, or runtime (including tool call inputs, tool outputs, sidechains, subagents, `transcript_full.jsonl`, and malformed JSON lines), matching exact ID tokens `[A-Za-z0-9_-]+`;
  tokens are collected from both the raw line and the line with each backslash run plus its escape letter (`\n`, `\t`, `\r`, `\b`, `\f`) or `\uXXXX` replaced by one space, so an ID after any JSON escape (including nested ones) is matched without decoding JSON;
  sorts places by line timestamp (timestamp-less lines last as `unknown-time`), prints the earliest five as `  <file> L<line> <time>`, and prints `  and N more places in M files` when more remain;
  an act without an ID prints `  the ledger holds no id` and a completed miss prints `  not found in the <N> records searched`.
- R5: Under the earliest place only, if the file is a Claude Code subagent record (`<project>/<session>/...`), prints `  a subagent's record; its session is <file>` and no messages;
  otherwise lists up to the last three messages of a person above that line in that file using `crates/ap/src/request.rs` rules (Claude Code main-chain human `user` and `attachment` `queued_command` lines;
  Antigravity main-chain `USER_INPUT` lines verified against `history.jsonl` within 60 s skew, resolving `truncated_fields` from `transcript_full.jsonl`), printing `  no message of a person found above it in that file` when none exist or `  messages of a person not checked` when verification could not run.
- R6: Prints paths as they are and never prints receivers, names, or message texts;
  supports `--since` (default `24h`), `--max-seconds` (default `90`), and `--json` (with the same facts, no `--content`, no `--to`, no hashes, no receiver check);
  sorts acts newest first;
  closes with the folders searched, change cutoff, file count, unreadable items, and that sessions on the PC and the phone (and Antigravity subagents' parents) are not here;
  when `--max-seconds` is reached, prints `stopped after <n> of <m> files` and exits 3.
