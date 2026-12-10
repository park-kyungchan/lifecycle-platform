# Merge-Candidate Push Drill (`cml-drill`)

- Date and time: 2026-12-10 between `00:21Z` and `00:28Z`
- Actor: execution Lead, by hand, with the host's login (`park-kyungchan`)
- Repository: `park-kyungchan/lifecycle-platform` (`<r>` below stands for `https://github.com/park-kyungchan/lifecycle-platform` or `repos/park-kyungchan/lifecycle-platform`)
- Advance approval: request `act-rq-f4df88f4c4388b680b2be67e5b6be87d`
- Source: the execution Lead's transcript (`drill/transcript.json` in the execution Lead's task directory), quoted in the unit interface with SHAs cut to 8 digits and status posts left out. All timestamps are quoted as printed.
- Invariant held: `main` (`787ee802`) and its ruleset (`24871580`, alongside tag ruleset `24871581`) were untouched; nothing was merged into `main`.

## 1. Setup

The drill created a temporary scratch branch `drill/cml-scratch` from `main` at `787ee802` plus one commit `t1` (`b456a39b`). Four pull requests (`#552` to `#555`) were opened into `drill/cml-scratch` from head branches created on `787ee802` (`drill/cml-h1` `405ddbc7`, `drill/cml-h2` `ffbee8d1`, `drill/cml-h3` `e0adadf0`, `drill/cml-h4` `f46f5896`). Every head commit included `[skip ci]` so that no Actions workflow ran (`gh run list` showed `[]` for drill branches, and no Actions minutes were spent).

Each merge candidate was built as the train builds it:

- `tree = git merge-tree --write-tree <tip> <head>`
- parents: `<tip>` (first parent) and `<head>` (second parent)
- subject: `"Merge pull request #N from park-kyungchan/<branch>"`
- fixed identity, the head's committer date

Each candidate was pushed first to an unprotected branch `drill/cml-cand-<n>` so commit statuses could be posted on it.

Three temporary rulesets were created and deleted during the drill (each verified immediately after creation by `GET`, returning `include: ["refs/heads/drill/cml-scratch"]`, `exclude: []`, and `bypass_actors: []`):

- **Ruleset R1** (id `29153201`): a copy of `github/ruleset-main.json` with `include: ["refs/heads/drill/cml-scratch"]`, required status check contexts `drill-a` and `drill-b` with no `integration_id` (posted with the host's login: this tests the rule shape, not the source binding of `main`'s `rust` `15368` and `lead-review` `5863852`), and `bypass_actors: []`. For T6 to T8 only, R1's `strict_required_status_checks_policy` was set to `false`, then restored to `true` before T9.
- **Ruleset A** (id `29153455`): `deletion`, `non_fast_forward`, and `required_status_checks` (`strict_required_status_checks_policy: true`, contexts `drill-a` and `drill-b`), with `bypass_actors: []`.
- **Ruleset B** (id `29153456`): `pull_request` (same parameters as `github/ruleset-main.json`), with `bypass_actors: []`.

Setup transcript:

```text
- 00:21:03Z github/apply --check before
  $ github/apply --check 
  -> exit 0: result "same", differences []
- 00:21:23Z open PR h1 into drill/cml-scratch
  $ gh pr create --base drill/cml-scratch --head drill/cml-h1 ...
  -> exit 0: <r>/pull/552
- 00:21:26Z open PR h2 into drill/cml-scratch
  $ gh pr create --base drill/cml-scratch --head drill/cml-h2 ...
  -> exit 0: <r>/pull/553
- 00:21:28Z open PR h3 into drill/cml-scratch
  $ gh pr create --base drill/cml-scratch --head drill/cml-h3 ...
  -> exit 0: <r>/pull/554
- 00:21:39Z Actions runs for the drill heads (expect none: [skip ci])
  $ gh run list --limit 20 --json headBranch,event,status,databaseId
  -> exit 0: []
- 00:21:40Z create ruleset R1 (copy of main, drill contexts, no bypass)
  $ gh api --method POST repos/<r>/rulesets --input <scratch>/r1.json
  -> exit 0: {"bypass_actors":[],"enforcement":"active","id":29153201,"include":["refs/heads/drill/cml-scratch"],"name":"drill cml: copy of main","rules":["deletion","non_fast_forward","pull_request","required_status_checks"]}
- 00:21:40Z GET R1 back
  $ gh api repos/<r>/rulesets/29153201
  -> exit 0: {"bypass_actors":[],"checks":[{"context":"drill-a"},{"context":"drill-b"}],"exclude":[],"id":29153201,"include":["refs/heads/drill/cml-scratch"]}
```

## 2. Questions and Evidence

## Q1. Does a checked two-parent candidate push to the protected branch as a fast-forward under the pull-request rule, by the host's login, with no bypass?

Transcript:

```text
- 00:21:53Z build candidate C1: merge-tree of tip b456a39b and head 405ddbc7 (PR #552)
  -> exit 0: 87a3aa0d
- 00:21:59Z T1: push C1 to drill/cml-scratch under R1, no bypass (fast-forward)
  $ git push origin 87a3aa0d:refs/heads/drill/cml-scratch
  -> exit 0: b456a39b..87a3aa0d 87a3aa0d -> drill/cml-scratch
- 00:22:23Z CONTROL A: push p2 to scratch with no statuses (R1, no bypass)
  $ git push origin 7aa16552:refs/heads/drill/cml-scratch
  -> exit 1: remote rejected (GH013): Changes must be made through a pull request. 2 of 2 required status checks are expected.
- 00:22:27Z CONTROL B: push p2 (plain commit, statuses passed) to scratch (R1, no bypass)
  $ git push origin 7aa16552:refs/heads/drill/cml-scratch
  -> exit 1: remote rejected (GH013): Changes must be made through a pull request.
- 00:22:45Z build candidate C2: merge-tree of tip 87a3aa0d and head ffbee8d1 (PR #553)
  -> exit 0: c0cc590c
- 00:22:58Z T4: push C2 again, statuses passed, under R1
  $ git push origin c0cc590c:refs/heads/drill/cml-scratch
  -> exit 1: remote rejected (GH013): Changes must be made through a pull request.
- 00:23:04Z PR #553 state after T4
  $ gh pr view 553 --json state,mergedAt,mergeCommit
  -> exit 0: {"mergeCommit":null,"mergedAt":null,"state":"OPEN"}
- 00:23:15Z rule suites of the scratch branch (GitHub evaluation log)
  $ gh api 'repos/<r>/rulesets/rule-suites?ref=refs/heads/drill/cml-scratch&time_period=hour'
  -> exit 0: [{"after_sha":"c0cc590c","before_sha":"87a3aa0d","evaluation_result":null,"id":5702445091,"pushed_at":"2026-12-10T00:22:58Z","result":"fail"},{"after_sha":"c0cc590c","before_sha":"87a3aa0d","evaluation_result":null,"id":5702442725,"pushed_at":"2026-12-10T00:22:49Z","result":"fail"},{"after_sha":"7aa16552","before_sha":"87a3aa0d","evaluation_result":null,"id":5702435802,"pushed_at":"2026-12-10T00:22:26Z","result":"fail"},{"after_sha":"7aa16552","before_sha":"87a3aa0d","evaluation_result":null,"id":5702434466,"pushed_at":"2026-12-10T00:22:22Z","result":"fail"},{"after_sha":"87a3aa0d","before_sha
- 00:23:20Z rule suite of T1 (pass), rule by rule
  $ gh api repos/<r>/rulesets/rule-suites/5702427109
  -> exit 0: {"result":"pass","rules":[{"details":null,"enforcement":"active","result":"pass","type":"secret_scanning"},{"details":null,"enforcement":"active","result":"pass","type":"required_status_checks"},{"details":null,"enforcement":"active","result":"pass","type":"pull_request"},{"details":null,"enforcement":"active","result":"pass","type":"non_fast_forward"},{"details":null,"enforcement":"active","result":"pass","type":"deletion"}]}
- 00:23:20Z rule suite of T4 (fail), rule by rule
  $ gh api repos/<r>/rulesets/rule-suites/5702445091
  -> exit 0: {"result":"fail","rules":[{"details":null,"enforcement":"active","result":"pass","type":"secret_scanning"},{"details":"Changes must be made through a pull request.","enforcement":"active","result":"fail","type":"pull_request"},{"details":null,"enforcement":"active","result":"pass","type":"required_status_checks"},{"details":null,"enforcement":"active","result":"pass","type":"non_fast_forward"},{"details":null,"enforcement":"active","result":"pass","type":"deletion"}]}
- 00:23:21Z PR #553 mergeability
  $ gh pr view 553 --json mergeable,mergeStateStatus,baseRefOid,headRefOid
  -> exit 0: {"baseRefOid":"b456a39b","headRefOid":"ffbee8d1","mergeStateStatus":"UNKNOWN","mergeable":"UNKNOWN"}
- 00:23:41Z PR #553 after waiting for GitHub to recompute
  $ gh pr view 553 --json mergeable,mergeStateStatus,baseRefOid
  -> exit 0: {"baseRefOid":"b456a39b","mergeStateStatus":"BEHIND","mergeable":"MERGEABLE"}
- 00:23:43Z T5: push C2 again (statuses passed), nothing else changed, under R1
  $ git push origin c0cc590c:refs/heads/drill/cml-scratch
  -> exit 1: remote rejected (GH013): Changes must be made through a pull request.
- 00:24:01Z update R1: strict_required_status_checks_policy false (only change)
  $ gh api --method PUT repos/<r>/rulesets/29153201 --input <scratch>/r1b.json
  -> exit 0: {"bypass_actors":[],"id":29153201,"include":["refs/heads/drill/cml-scratch"],"strict":false}
- 00:24:12Z PR #553 merge state
  $ gh pr view 553 --json mergeable,mergeStateStatus
  -> exit 0: {"mergeStateStatus":"BLOCKED","mergeable":"MERGEABLE"}
- 00:24:14Z T6: push C2 (statuses on C2 only, none on head h2), R1 non-strict
  $ git push origin c0cc590c:refs/heads/drill/cml-scratch
  -> exit 1: remote rejected (GH013): Changes must be made through a pull request.
- 00:24:26Z PR #553 merge state
  $ gh pr view 553 --json mergeable,mergeStateStatus
  -> exit 0: {"mergeStateStatus":"CLEAN","mergeable":"MERGEABLE"}
- 00:24:29Z T7: push C2 (statuses on C2 and on head h2), R1 non-strict
  $ git push origin c0cc590c:refs/heads/drill/cml-scratch
  -> exit 1: remote rejected (GH013): Changes must be made through a pull request.
- 00:24:33Z PR #553 state after
  $ gh pr view 553 --json state,mergedAt,mergeCommit
  -> exit 0: {"mergeCommit":null,"mergedAt":null,"state":"OPEN"}
- 00:24:46Z ls-remote refs/pull/55[234]
  $ git ls-remote origin 'refs/pull/552/*' 'refs/pull/553/*' 'refs/pull/554/*'
  -> exit 0: 405ddbc7 refs/pull/552/head ffbee8d1 refs/pull/553/head 0614d2d7 refs/pull/553/merge e0adadf0 refs/pull/554/head 1c0a4491 refs/pull/554/merge
- 00:24:47Z fetch refs/pull/553/merge: parents and tree vs C2
  $ git fetch -q origin refs/pull/553/merge && git log -1 --format='commit %H%nparents %P%ntree %T' FETCH_HEAD && echo "C2 tree $(git rev-parse c0cc590c^{tree})"
  -> exit 0: commit 0614d2d7 parents b456a39b ffbee8d1 tree df2de31a C2 tree 6422f8f4
- 00:24:47Z REST pulls/553 base.sha and merge_commit_sha
  $ gh api repos/<r>/pulls/553
  -> exit 0: {"base_sha":"b456a39b","merge_commit_sha":"0614d2d7","mergeable_state":"clean"}
- 00:25:03Z PATCH pulls/553 base=drill/cml-scratch (same base, asks GitHub to re-sync)
  $ gh api --method PATCH repos/<r>/pulls/553 -f base=drill/cml-scratch
  -> exit 0: {"base_sha":"87a3aa0d","mergeable_state":"unknown"}
- 00:25:14Z pulls/553 after the PATCH
  $ gh api repos/.../pulls/553
  -> exit 0: {"base_sha":"87a3aa0d","merge_commit_sha":"0614d2d7","mergeable_state":"clean"}
- 00:25:16Z T8: push C2 (statuses on C2 and h2) after GitHub re-synced the base, R1 non-strict
  $ git push origin c0cc590c:refs/heads/drill/cml-scratch
  -> exit 0: 87a3aa0d..c0cc590c c0cc590c -> drill/cml-scratch
- 00:25:39Z update R1 back to strict true (main's value)
  $ gh api --method PUT repos/<r>/rulesets/29153201 --input <scratch>/r1.json
  -> exit 0: {"bypass_actors":[],"id":29153201,"strict":true}
- 00:25:40Z build candidate C3: merge-tree of tip c0cc590c and head e0adadf0 (PR #554)
  -> exit 0: ac0ef690
- 00:25:44Z PATCH pulls/554 base (re-sync)
  $ gh api --method PATCH repos/<r>/pulls/554 -f base=drill/cml-scratch
  -> exit 0: {"base_sha":"c0cc590c"}
- 00:25:55Z pulls/554 after re-sync
  $ gh api repos/.../pulls/554
  -> exit 0: {"base_sha":"c0cc590c","mergeable_state":"behind"}
- 00:25:57Z T9: push C3 (statuses on C3 only), base synced, R1 strict true, no bypass
  $ git push origin ac0ef690:refs/heads/drill/cml-scratch
  -> exit 0: c0cc590c..ac0ef690 ac0ef690 -> drill/cml-scratch
```

(See also `T12` in Q5 under rulesets `A + B`.)

**Answer:** **YES**, on one condition: GitHub's recorded base of the pull request (REST `pulls/<n>` `.base.sha`) equals the branch tip the push moves from.

- `T1` (PR `#552`, recorded base at `t1` `b456a39b` = branch tip) and `T8`, `T9`, and `T12` (after the recorded base was re-synced) were accepted with no bypass.
- `T4`, `T5`, `T6`, and `T7` (PR `#553` recorded base still `b456a39b` while the branch tip was `87a3aa0d`) were refused with `"Changes must be made through a pull request."` even though the candidate's statuses had passed and, for `T7`, the pull request was `CLEAN`.
- GitHub did not move the recorded base by itself in the 2 min 47 s from `00:22:00Z` to `00:24:47Z`. A `PATCH` of the pull request with its own base (`gh api --method PATCH repos/<r>/pulls/<n> -f base=<branch>`) moved `.base.sha` to `87a3aa0d` at once, and the push after it was accepted (`T8`).
- The rule-suite log (`GET repos/<r>/rulesets/rule-suites/<id>`) shows `T1` (`5702427109`) passing every rule (`secret_scanning`, `required_status_checks`, `pull_request`, `non_fast_forward`, `deletion`) and `T4` (`5702445091`) failing on `pull_request` alone.

## Q2. Which checks does GitHub judge on such a push?

Transcript:

```text
- 00:22:50Z T2: push C2 (merge candidate of PR #553, NO statuses) under R1
  $ git push origin c0cc590c:refs/heads/drill/cml-scratch
  -> exit 1: remote rejected (GH013): Changes must be made through a pull request. 2 of 2 required status checks are expected.
- 00:25:57Z T9: push C3 (statuses on C3 only), base synced, R1 strict true, no bypass
  $ git push origin ac0ef690:refs/heads/drill/cml-scratch
  -> exit 0: c0cc590c..ac0ef690 ac0ef690 -> drill/cml-scratch
- 00:26:45Z T10: A+B, push C4 (no statuses), base synced
  $ git push origin 99ee0915:refs/heads/drill/cml-scratch
  -> exit 1: remote rejected (GH013): 2 of 2 required status checks are expected.
```

**Answer:** The `required_status_checks` rule judges the pushed commit (the candidate): `T2` and `T10` (no statuses on the candidate) were refused `"2 of 2 required status checks are expected."` The head's own statuses and the strict up-to-date policy did not matter: `T9` was accepted with `strict` `true`, the pull request `"behind"`, and no status on the head.

## Q3. Is the pull request then shown merged?

Transcript:

```text
- 00:22:00Z PR #552 state after T1
  $ gh pr view 552 --json state,mergedAt,mergeCommit
  -> exit 0: {"mergeCommit":null,"mergedAt":null,"state":"OPEN"}
- 00:22:18Z PR #552 state at 00:22:18Z
  $ gh pr view 552 --json state,mergedAt,mergeCommit
  -> exit 0: {"mergeCommit":{"oid":"87a3aa0d"},"mergedAt":"2026-12-10T00:22:00Z","state":"MERGED"}
- 00:25:21Z PR #553 state after T8
  $ gh pr view 553 --json state,mergedAt,mergeCommit
  -> exit 0: {"mergeCommit":{"oid":"c0cc590c"},"mergedAt":"2026-12-10T00:25:17Z","state":"MERGED"}
- 00:26:22Z PR #554 state after T9
  $ gh pr view 554 --json state,mergedAt,mergeCommit
  -> exit 0: {"mergeCommit":{"oid":"ac0ef690"},"mergedAt":"2026-12-10T00:25:58Z","state":"MERGED"}
- 00:26:59Z PR #555 state after T12
  $ gh pr view 555 --json state,mergedAt,mergeCommit
  -> exit 0: {"mergeCommit":{"oid":"99ee0915"},"mergedAt":"2026-12-10T00:26:55Z","state":"MERGED"}
```

(Note: the two reads of PR `#552` were at `00:22:00Z` and `00:22:18Z`, with `mergedAt` `2026-12-10T00:22:00Z`.)

**Answer:** **YES**: `#552`, `#553`, `#554`, and `#555` each became `MERGED` with `mergeCommit` equal to the pushed candidate (`87a3aa0d`, `c0cc590c`, `ac0ef690`, `99ee0915`), seconds after the push.

## Q4. Is the push refused when the branch moved?

Transcript:

```text
- 00:22:50Z build candidate C3-stale: merge-tree of tip b456a39b and head e0adadf0 (PR #554)
  -> exit 0: d3a71c9c
- 00:22:55Z T3: push C3-stale (base t1, branch is at C1: not a fast-forward, no force) under R1
  $ git push origin d3a71c9c:refs/heads/drill/cml-scratch
  -> exit 1: ! [rejected] d3a71c9c -> drill/cml-scratch (non-fast-forward)
```

**Answer:** **YES**: `T3`, a candidate built on the old tip `t1` (`b456a39b`) after the branch had moved to `87a3aa0d`, was rejected by Git as `non-fast-forward` (no force was used; the `non_fast_forward` rule would refuse a forced one and was not tried).

## Q5. Do rulesets A and B together enforce what the one ruleset does?

Transcript:

```text
- 00:26:23Z delete R1
  $ gh api --method DELETE repos/<r>/rulesets/29153201 && echo deleted 29153201
  -> exit 0: deleted 29153201
- 00:26:23Z create ruleset A
  $ gh api --method POST repos/<r>/rulesets --input <scratch>/a.json
  -> exit 0: {"bypass_actors":[],"exclude":[],"id":29153455,"include":["refs/heads/drill/cml-scratch"],"rules":["deletion","non_fast_forward","required_status_checks"]}
- 00:26:24Z create ruleset B
  $ gh api --method POST repos/<r>/rulesets --input <scratch>/b.json
  -> exit 0: {"bypass_actors":[],"exclude":[],"id":29153456,"include":["refs/heads/drill/cml-scratch"],"rules":["pull_request"]}
- 00:26:26Z push head h4
  $ git push origin f46f5896:refs/heads/drill/cml-h4
  -> exit 0: remote: remote: Create a pull request for 'drill/cml-h4' on GitHub by visiting: remote: <r>/pull/new/drill/cml-h4 remote: To https://github.com/park-kyungchan/lifecycle-platform.git * [new branch] f46f5896 -> drill/cml-h4
- 00:26:28Z open PR h4 into drill/cml-scratch
  $ gh pr create --base drill/cml-scratch --head drill/cml-h4 ...
  -> exit 0: <r>/pull/555
- 00:26:29Z build candidate C4: merge-tree of tip ac0ef690 and head f46f5896 (PR #555)
  -> exit 0: 99ee0915
- 00:26:32Z PATCH pulls/555 base (re-sync)
  $ gh api --method PATCH repos/<r>/pulls/555 -f base=drill/cml-scratch
  -> exit 0: {"base_sha":"ac0ef690"}
- 00:26:43Z pulls/555 after re-sync
  $ gh api repos/.../pulls/555
  -> exit 0: {"base_sha":"ac0ef690","mergeable_state":"behind"}
- 00:26:45Z T10: A+B, push C4 (no statuses), base synced
  $ git push origin 99ee0915:refs/heads/drill/cml-scratch
  -> exit 1: remote rejected (GH013): 2 of 2 required status checks are expected.
- 00:26:50Z T11: A+B, push p5 (plain commit, statuses passed)
  $ git push origin 1310af69:refs/heads/drill/cml-scratch
  -> exit 1: remote rejected (GH013): Changes must be made through a pull request.
- 00:26:54Z T12: A+B, push C4 (statuses passed), base synced
  $ git push origin 99ee0915:refs/heads/drill/cml-scratch
  -> exit 0: ac0ef690..99ee0915 99ee0915 -> drill/cml-scratch
- 00:26:59Z PR #555 state after T12
  $ gh pr view 555 --json state,mergedAt,mergeCommit
  -> exit 0: {"mergeCommit":{"oid":"99ee0915"},"mergedAt":"2026-12-10T00:26:55Z","state":"MERGED"}
```

**Answer:** **YES** for every case tried: no statuses on the candidate refused by `A` (`T10`), a plain commit with passed statuses refused by `B` (`T11`), and a checked candidate with a synced base accepted (`T12`) — the same three outcomes as `R1` (`T2`, `CONTROL A`/`CONTROL B`, `T9`). With no bypass needed, the split into `A` and `B` is not needed for the push; whether `cml-rules` keeps the split is `cml-rules`'s decision.

## Q6. By the Lead's App?

Not run (no transcript command).

**Answer:** **NOT RUN**: the App `kc-ap-lead` holds `Commit statuses: read and write` and nothing else (`github/README.md`, the credentials table and section `(ii)`); a `git push` needs `Contents: write`, so GitHub would refuse it before any rule. Since the host's login pushes with no bypass (Q1), `docs/designs/cicd-merge-lifecycle.md` section 6 point 4 (App `contents: write`) is not needed.

## 3. Cleanup and Readbacks

All three temporary rulesets (`R1` `29153201`, `A` `29153455`, `B` `29153456`) and all drill branches were deleted, and the repository state was read back:

```text
- 00:26:23Z delete R1
  $ gh api --method DELETE repos/<r>/rulesets/29153201 && echo deleted 29153201
  -> exit 0: deleted 29153201
- 00:27:08Z delete ruleset A
  $ gh api --method DELETE repos/<r>/rulesets/29153455 && echo deleted 29153455
  -> exit 0: deleted 29153455
- 00:27:08Z delete ruleset B
  $ gh api --method DELETE repos/<r>/rulesets/29153456 && echo deleted 29153456
  -> exit 0: deleted 29153456
- 00:27:11Z delete drill branches
  $ git push origin :refs/heads/drill/cml-cand-1 :refs/heads/drill/cml-cand-2 :refs/heads/drill/cml-cand-3 :refs/heads/drill/cml-cand-3s :refs/heads/drill/cml-cand-4 :refs/heads/drill/cml-cand-p2 :refs/heads/drill/cml-cand-p5 :refs/heads/drill/cml-scratch
  -> exit 0: To https://github.com/park-kyungchan/lifecycle-platform.git - [deleted] drill/cml-cand-1 - [deleted] drill/cml-cand-2 - [deleted] drill/cml-cand-3 - [deleted] drill/cml-cand-3s - [deleted] drill/cml-cand-4 - [deleted] drill/cml-cand-p2 - [deleted] drill/cml-cand-p5 - [deleted] drill/cml-scratch
- 00:27:12Z drill branches left (expect none)
  $ git ls-remote --heads origin 'drill/*' | wc -l
  -> exit 0: 0
- 00:27:13Z rulesets after (expect only main and tags)
  $ gh api repos/<r>/rulesets
  -> exit 0: [{"id":24871581,"name":"Preserve immutable tags"},{"id":24871580,"name":"Protected main with exact native review"}]
- 00:27:18Z github/apply --check after
  $ github/apply --check 
  -> exit 0: result "same", differences []
- 00:27:19Z PRs of the drill (all merged into the scratch branch, none into main)
  $ gh pr list --state all --search 'cml-drill scratch in:title' --json number,state,baseRefName,mergeCommit
  -> exit 0: [{"base":"drill/cml-scratch","merge":"99ee0915","number":555,"state":"MERGED"},{"base":"drill/cml-scratch","merge":"ac0ef690","number":554,"state":"MERGED"},{"base":"drill/cml-scratch","merge":"c0cc590c","number":553,"state":"MERGED"},{"base":"drill/cml-scratch","merge":"87a3aa0d","number":552,"state":"MERGED"}]
- 00:27:19Z main unchanged
  $ git ls-remote origin refs/heads/main
  -> exit 0: 787ee802 refs/heads/main
```

Cost and residual state: no Actions minutes were spent (every head carried `[skip ci]`). The four drill pull requests `#552` to `#555` remain on GitHub as `MERGED` into the deleted scratch branch (`base` `drill/cml-scratch`, never `main`): any count of merged pull requests must filter on base `main`.

## 4. Decisions for `cml-merge` and `cml-rules`

- **For `cml-merge` (landing mode `machine_merge`):** land by `git push` of the candidate with the host's login and no bypass, after:
  1. the candidate's required checks passed on the candidate itself, and
  2. a read of `pulls/<n>` `.base.sha` equals the trunk's tip; when `.base.sha` differs, re-sync it with `gh api --method PATCH repos/<r>/pulls/<n> -f base=<branch>` and read `pulls/<n>` again.
  3. A push refused with `"Changes must be made through a pull request."` (`GH013`) is a stale recorded base (a refusal to re-sync once and retry), not a moved branch (which is Git's `non-fast-forward` rejection of `T3`) and not a landing.
  - **Gap to update in design and spec:** this landing step of Q1 (reading `pulls/<n>` `.base.sha`, PATCHing the pull request with its own base when it differs, reading again, and distinguishing `GH013` stale recorded base from Git `non-fast-forward`) is in neither `docs/designs/cicd-merge-lifecycle.md` section 2.3 step 5 nor `specs/ap/merge.md` R9. It is not presented as already in the design; `cml-merge`, `specs/ap/merge.md` R9, and `docs/designs/cicd-merge-lifecycle.md` section 2.3 must take it up.
- **For `cml-rules`:** Ruleset B needs no bypass actor (`bypass_actors: []`); the Admin bypass can end in `cml-rules` for the train's push. This agrees with `docs/designs/cicd-merge-lifecycle.md` section 2.6 (ruleset B `"or none"`). Because no bypass is needed, splitting into rulesets A and B is not needed for the push; whether `cml-rules` keeps the split is `cml-rules`'s decision. Section 6 point 4 (giving the Lead's App `contents: write`) is not needed.

## 5. What the Drill Did Not Test

- **Source binding (`integration_id`) of required status check contexts:** the drill used `drill-a` and `drill-b` with no `integration_id`, posted by the host's login; `main` pins `rust` to GitHub Actions (`15368`) and `lead-review` to the Lead's App (`5863852`).
- **A push by a non-admin identity:** all pushes ran with the host's login (`park-kyungchan`), although `bypass_actors` was empty (`[]`).
- **A push by the Lead's App `kc-ap-lead`:** not run because the App holds only `Commit statuses: read and write`.
- **`deletion` and `non_fast_forward` under ruleset A:** neither rule was exercised under `A` (`T3` ran under `R1` without `--force` and was rejected by Git before any rule).
- **GitHub's own timing for re-syncing a pull request's recorded base:** observed not to move within 2 min 47 s (`00:22:00Z` to `00:24:47Z`) without a `PATCH`.
