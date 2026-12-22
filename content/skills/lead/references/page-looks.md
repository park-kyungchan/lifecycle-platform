# High-risk review and mid-course triage

Read only for `High`-risk (`contract`/`effect`/engine/schema/security/deploy/guarded) work or when a unit stops mid-course. `Low` and `Medium` work skip separate page writer and page look steps (risk-tiered lean pipeline).

## 1. High-risk review discipline

For `High`-risk units, fix the contract and executable acceptance up front (`specs/`, `ont schema plan`, `ap unit ready`). The one review is the cross-family diff review (at most two external rounds). A page look runs only for a `contract`/`effect` unit without a repository and blocks on `check`, `write_set`, `unguarded_effect`. Re-review a page (`--again <reason>`) only after amending it or when a base fact moved. After 3 repairs, a plan look or a unit-less PR review needs `--again` naming a user request said after the newest repair.

## 2. Design owner consult

Escalate to the design owner only on concrete blockers: a `decision needed` blocking finding (a listed departure that changes what a caller relies on), `page_cannot_hold`, or a base contradiction. Send one message of at most five questions and record the decision in `notes` via `ap unit amend`.

## 3. Before ready

Check that every `High`-risk acceptance probe and schema dry-run (`ontology/try <candidate schema file>`, which tries it on a copy of the live data) runs cleanly on a disposable target or is noted for the implementer before `ap unit ready <key>`.

## 4. A bottleneck mid-course

The execution Lead classes each mid-course bottleneck and resolves it:

- (a) wrong scope/page: amend only the member the report names.
- (b) platform defect: open a `bottleneck` finding (`open_finding`) with workaround and <=24 h expiry, or schedule a direct fix unit.
- (c) changed requirement: record user words via `ap request`; re-plan inside the confirmed objective, or escalate objective changes to the user.
- (d) design gap: consult the design owner (section 2); update affected contracts before continuing.

Informational observations become `note` findings, never `notes` churn on accepted units.
