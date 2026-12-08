# Durable event orchestrator (`ap orchestrate`)

Purpose: provide a zero-compute-when-idle durable event orchestrator for managed agent sessions, combining an append-only execution ledger (`step_run` idempotent replay and `signal_wait`/`signal_recv` suspend/rehydrate), immutable L3 session-boundary affinity, declarative Palantir Automate rules (condition, effect, cooldown, fallback), and an event inbox.

## Requirements

- R1: Session state machine. Each `AgentSession` holds `id`, optional `unit` and `intent`, `risk_tier` (`low`, `medium`, `high`), `state` (`queued`, `running`, `waiting_signal`, `completed`, `failed`, `paused`), `runtime`, `model`, `effort`, `account`, optional `signal_kind`, `ledger_seq`, `created_at` and `updated_at`, persisted atomically under `--state-dir` (default `/var/lib/agent-platform/orchestrator`).
- R2: L3 session-boundary affinity. Once `(runtime, model, effort, account)` is pinned by `ap orchestrate start`, subsequent `start` calls with differing affinity, mid-session `step` calls attempting to change affinity, `signal` deliveries and `tick` sweeps never mutate those four fields; conflicting affinity requests are refused with code `affinity_immutable`.
- R3: Durable append-only ledger. Every state transition appends one `SessionEvent` line (`seq`, `session`, `kind` in `step_run|signal_wait|signal_recv|checkpoint|error`, `idempotency_key`, `step_name`, `outcome`, `payload_digest`, `payload`, `at`) to `<state-dir>/ledger.jsonl` and syncs before atomically replacing `<state-dir>/state.json`.
- R4: Idempotent step replay. Calling `step_run(session, idempotency_key, step_name)` when `(session, idempotency_key)` is already recorded in the ledger short-circuits without appending a duplicate ledger entry or mutating `ledger_seq`, returning `replayed: true` with the cached event.
- R5: Zero-compute suspend and rehydrate. `signal_wait(session, signal_kind)` transitions the session to `waiting_signal` with `signal_kind` set (`suspended: true`, `zero_compute: true`); `signal_recv(session, signal_kind, payload)` validates the waiting state and matching `signal_kind` (refusing `session_not_waiting` or `signal_mismatch`), clears `signal_kind` and transitions the session back to `queued` or `running`.
- R6: Declarative automation rules. An `AutomationRule` (`name`, `event_kind`, `condition`, `effect_action`, optional `fallback_action`, `enabled`, `cooldown_seconds`, `last_fired_at`) evaluates matching inbox events in deterministic name order: disabled or unmatched rules do not fire, invocations inside `cooldown_seconds` record `cooldown_skipped`, and a failed primary effect invokes `fallback_action` and records `fallback_fired`.
- R7: Event inbox and tick sweep. `ap orchestrate emit` enqueues `InboxEvent` entries idempotently by `id`; `ap orchestrate tick` drains unprocessed events, delivers matching session signals, evaluates Automate rules and reports ready, running and waiting sessions.
- R8: Zero-work idle tick and read-only status. When the inbox has no unprocessed events (or the state directory does not yet exist), `ap orchestrate tick` returns `idle: true` with `events_processed: 0` without creating or mutating state files; `ap orchestrate status` prints a read-only JSON summary of sessions, ledger count, waiting signals, rules and inbox depth.
- R9: Confined timer fallback. `deploy/ap-orchestrate.service` runs `/usr/local/bin/ap orchestrate tick` under `CPUQuota=15%`, `ONT_ROLE=dispatch` and systemd hardening matching `deploy/ap-work.service`, triggered every 5 minutes by `deploy/ap-orchestrate.timer`.

## Interface

- CLI: `ap orchestrate start|step|signal|emit|rule|tick|status [--state-dir <dir>]`
- State files: `<state-dir>/state.json`, `<state-dir>/ledger.jsonl`, `<state-dir>/orchestrate.lock`
- Systemd units: `deploy/ap-orchestrate.service`, `deploy/ap-orchestrate.timer`
- Tests: `crates/ap/tests/orchestrate.rs`
