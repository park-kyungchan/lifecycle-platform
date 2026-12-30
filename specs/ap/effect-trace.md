# Read-only trace of outbound effects: `scripts/ap-effect-trace`

Purpose: step 1 of tracing every effect that leaves this host back to the session that ran it and the owner's typed words before the call, using only the ledgers and session records that already exist on disk.

## Requirements

- R1: `scripts/ap-effect-trace` uses the Python standard library only, opens every ledger and session record read-only without creating any file (LINE SQLite uses `mode=ro` without `immutable=1` when both `-wal` and `-shm` exist so newest rows are read without creating files or changing `.sqlite`/`-wal`—SQLite still updates its WAL read-mark in the existing `-shm` when writable—and `mode=ro&immutable=1` when there is no `-wal` or when `-wal` exists without `-shm`, warning if `-wal` is non-empty without failing the run).
- R2: Reads three ledgers with defaults from their source code: phone broker journal (`/var/lib/phoneagent/state/phone-harness/approvals-log.jsonl`) and proposals (`/var/lib/phoneagent/state/phone-harness/approvals.json`), LINE gateway SQLite `outbound_messages` (`/var/lib/line-gateway/queue.sqlite`), and edu-ops attempts (`/var/lib/academy-gated-writes/attempts.jsonl`), each overridable by flag;
  each row ends as `sent`, `not_sent`, or `unknown` from the ledger alone, never from an agent's text;
  an absent or unreadable ledger is named in the closing lines while the other ledgers continue.
- R3: Scans Claude Code (`/root/.claude/projects/*/*.jsonl`) and Antigravity (`<home>/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript.jsonl` for `/root` and each `/root/.agy-accounts/*`) newest first, skipping files older than `--since` (with skew margin);
  before JSON parsing, reads raw bytes in blocks and skips files holding neither a ledger id nor a sending connector tool name (parsing ledger-id sessions first);
  a session owns a ledger row only when the exact ledger id appears as a standalone token in a tool call output of that session, else `no session found` (never guessed by time).
- R4: Connector tool calls (`mail`, `slack`, `share`, `calendar`) that send, share, or create for others are emitted from session records without a ledger, with `end` taken from the tool's own answer or `unknown`;
  in Claude Code REPL tool code, `tools.mcp__...(` and bracket-form calls to sending connector tools are emitted with `end` `unknown` and raw state `called in a script` (`line-ctl send` and `phone-approve` are tracked only through their ledgers).
- R5: Identifies owner-typed lines using the authority of `crates/ap/src/request.rs` (`from_record`, `agy_verified_line`, `user_said`) and `specs/ap/request.md#R7`: Claude Code `user` lines that are not tool results, meta, compact summary, sidechain, peer messages, or harness envelopes (with marked slash commands keeping their args), plus `attachment` `queued_command` of human origin and `queue-operation` `enqueue` backed by a human line;
  Antigravity `USER_INPUT` lines (resolving `truncated_fields` from `transcript_full.jsonl`) verified against `history.jsonl` within 60 s skew;
  headless sessions report `no person in this session`.
- R6: Reports the last three owner lines before the call as line number and UTC time, and `receiver named by the owner (number or address): yes/no` from whether the receiver's digits or address appear in owner lines within the 24 hours before the call (excluding `<pasted_content>` blocks and never counting tool results; names are not resolved).
- R7: Default output prints at most four lines per effect (who wanted it, who did it, what, how it ended) with no names, numbers, addresses, or message texts, replacing the receiver with the first 12 hex digits of HMAC-SHA256 under a random per-run key;
  `--json` without `--content` carries the same redaction with the full HMAC-SHA256 digest;
  `--content` reveals them only when stdout is a terminal (exit 2 otherwise).
- R8: Supports `--since` (`24h`, `7d`, `<N>m|h|d`, or UTC), `--channel`, `--to`, `--session`, `--json`, and `--content`, sorts newest first, closes with what cannot be seen (PC and phone Claude app sessions, scripts whose output names no id, deleted records, dynamic or aliased calls in scripts with `line-ctl send` and `phone-approve` only via ledgers, and that root could change every record), and stops with exit 3 naming how many session records were not read if memory reaches 380 MiB or elapsed time reaches 30 s.
