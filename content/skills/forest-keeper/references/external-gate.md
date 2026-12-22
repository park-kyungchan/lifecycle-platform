# External gate

Goal: a design that is expensive to get wrong is read by a model of another family before it is built, because a model does not reliably see the faults in its own work.

Do not write model names or schemas into this gate by hand, and do not edit the live `/etc/agent-platform/policy.json`; a change to it goes through a pull request and delivery.

## When it applies

| Work | External review | Check that must pass |
| --- | --- | --- |
| Whole-host, orchestration or delivery design | Required | `ap intent check-design --strict <path>`, then `mark_design_reviewed` |
| Schema, engine, security or policy | Required | `ci/check-schema-criteria.py`; for the schema also `ci/check-ontology-pr.py`, with the table of `ontology/try` in the pull request |
| Skills or `AGENTS.md` | Required | `ci/check-content.py` |
| Medium or low risk | Optional | `ap check` |

The first stage writes the design with `ap-adhoc-run --runtime agy --task design`. The second stage reviews it with `ap-adhoc-run --runtime auto --task review --author-sidecar <stage 1 sidecar> --target-artifact <design>`. Both also need `--trace-id`, `--prompt-file` and `--out`; see `ap-adhoc-run --help`.

## Guards

With `--check-design-strict` the tool first runs `ap intent check-design --strict` and stops with `design_gate_failed` if it fails. When the prompt and the context files together pass `MAX_AGY_PROMPT_BYTES`, it stops with `context_size_exceeded`.

An AGY run gets a preamble that forbids tools, and it is never started with an option that skips permission prompts. A Codex run is checked against its five-hour quota in its own home (`account_aliases`): below the floor it is refused `codex_5h_quota_below_floor`, and when the quota is missing, stale or matches no account it is refused `codex_5h_quota_unmeasured`.

## Rounds

There are at most two external review rounds. The first reviews the design and the second checks the patch. `--runtime auto` chooses the reviewer, always of another family than the author. A finding without a citation counts as `[Must-Fix]`. Stop on drift, on a quota refusal or when both rounds are used. If a `[Must-Fix]` is still open after the second round, do not start a third: redesign, or put the choice to the user.

The first stage must test the answer NO, meaning "do not build this" (`construct=none` for an Ontology construct). The second stage marks a biased framing, or a missing NO answer, as `[Must-Fix]`.

## What a valid review run shows

The review's sidecar file must show all of these:

- `exit_code` is 0, `failure_reason` is null, and `timed_out` and `dry_run` are false.
- `output_sha256` is the SHA-256 of the review text, which is not empty.
- `author_provenance` is `verified_sidecar` or `explicit_flag`.
- `author_family` is known (not null and not `unknown`) and `model_family` differs from it.
- `target_artifact_sha256` is the SHA-256 of the design.

SHA-256 proves only that the files on this host are the ones that were read.

## Confirming the intent

The calls take JSON on standard input. The rules are in `specs/ap/intent.md` R9 to R11, R16 and R27, and a worked example is in `ontology/rehearsal.sh`. Before step 1 and step 5, run the read-only pre-flight `{"op":"readiness","intent","for","agent","session",...}` with the arguments of that step and no `request_id`, and go on only when it answers `ready` true.

1. Link the design with `ap intent` `{"op":"design",...}`, without `ONT_ROLE=lead` in the environment. Go on only when the review says `Verdict: ACCEPT` with no `[Must-Fix]`, its provenance is `verified_sidecar`, and the SHA-256 of the design and of the report match the files as they are now.
2. With `ONT_ROLE=lead ont action apply`, run `start_unit_review` with `kind` `plan`, `head` equal to `target_artifact_sha256`, `model`, `effort`, `prompt`, `prompt_sha256` and the full Id of the `intent`.
3. In the same way run `close_unit_review` with the `review` Id from `result.edits[]`, `verdict` `accept`, the reviewer's session in `parameters.session`, `report` and `report_sha256`.
4. Read the intent and the review with two `ont get` calls. When the design's current SHA-256 equals `review.head` and the digest, run `mark_design_reviewed` with `intent`, `review` and `digest` (it becomes `intent.plan_design`) and the `expected` revisions of both objects.
5. If the intent is still `draft` or `assumed`, run `ap intent` `{"op":"confirm",...}` without `ONT_ROLE=lead`. Either give `by`, a message of the user whose `said_at` is later than `amended_at` (never work around `by_older_than_amendment`), or give `delegation` with `reason` from the session that is `intent.lead_session`.

Always finish by reading the intent back with `{"op":"show"}`: check its status, and that `design`, `plan_design`, the digest and the file's current SHA-256 agree.
