# High-risk review and mid-course triage

Read only for `High`-risk (`contract`/`effect`/engine/schema/security/deploy/guarded) work or when a unit stops mid-course. `Low` and `Medium` work skip separate page writer and page look steps (risk-tiered lean pipeline).

## 1. High-risk review discipline

For `High`-risk units, fix the contract and executable acceptance up front (`specs/`, `ont schema plan`, `ap unit ready`). Cap review iterations at 3 rounds. Re-review (`ap unit review <key> --again <reason>`) only after amending a page field or when a concrete base fact moved (merged dependency, spec clause, or schema plan). Without `--again`, reviewing an already-accepted digest is refused `already_reviewed`.

## 2. Design owner consult

Skip separate readings cards for normal work. Escalate to the design owner only on concrete blockers: a `decision needed` blocking finding, `page_cannot_hold`, or a base contradiction. Send one message of at most five questions and record the decision in `notes` via `ap unit amend`.

## 3. Before ready

Check that every `High`-risk acceptance probe and schema/scenario dry-run (`ont schema plan`, `ont scenario`) runs cleanly on a disposable target or is noted for the implementer before `ap unit ready <key>`.

## 4. A bottleneck mid-course

The execution Lead classes each mid-course bottleneck and resolves it:

- (a) wrong scope/page: amend only the member the report names.
- (b) platform defect: open a `bottleneck` finding (`open_finding`) with workaround and <=24 h expiry, or schedule a direct fix unit.
- (c) changed requirement: record user words via `ap request`; re-plan inside the confirmed objective, or escalate objective changes to the user.
- (d) design gap: consult the design owner (section 2); update affected contracts before continuing.

Informational observations become `note` findings, never `notes` churn on accepted units.
