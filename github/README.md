# GitHub settings as files

The rulesets and repository settings of the platform repositories, kept as files and applied with one
script. The files are the wanted state; GitHub is compared with them and changed to match them.

## What the files hold

| File | What it is |
| --- | --- |
| `ruleset-main-checks.json` | Ruleset A of the branch `main`: keeps the live name `Protected main with exact native review`, no deletion, no force-push, the required checks `rust` (GitHub Actions, 15368) and `lead-review` (the Lead's App, 5863852) with the strict policy, and no bypass actor (`bypass_actors: []`). Updated in place by `github/apply` so no repository loses its required checks between writes. |
| `ruleset-main-pull-request.json` | Ruleset B of the branch `main`: `Require pull request on main`, requiring a pull request merged by merge commit only (and no bypass actor, as `cml-drill` established for checked merge candidates with a synced base). |
| `ruleset-tags.json` | The ruleset of every tag: no deletion, no force-push. |
| `repositories.json` | The list of the ruleset files every listed repository gets (`rulesets`), one entry per repository (`repositories`: the merge buttons (`settings`), the Actions policy (`actions`), Dependabot alerts (`vulnerability_alerts`), Dependabot security pull requests (`automated_security_fixes`), secret scanning and its push protection (`secret_scanning`, `secret_scanning_push_protection`) and the names of the wanted Actions secrets (`actions_secrets`, "Actions secrets" below)), and the declared `visibility` map (`OWNER/NAME` to `"private"` or `"public"`, covering every repository under `repositories` and any visibility-only repositories). An entry holds `secret_scanning` and `secret_scanning_push_protection` only for a repository whose `repos/<r>` answer holds `security_and_analysis`. An entry may hold `repository` alone, which gets the rulesets and nothing else. |
| `apply` | The script that compares and applies, through `gh api` with the caller's own login. |
| `test_apply.py`, `fixtures/` | Its tests, against a fake `gh` (`fixtures/fake_gh.py`) that answers from invented repositories. No test reaches GitHub. |

A ruleset file holds exactly the members `name`, `target`, `enforcement`, `conditions`, `rules` and
`bypass_actors`. A live ruleset matches a file's by `name` and `target`; two rulesets are the same when
these six members are equal as JSON values. A member an entry of `repositories.json` does not hold is not
managed: it is never compared and never written. A live ruleset that no file names is reported with
`wanted` null and is never changed or deleted.

The file names four repositories. Two are the repositories of the host, by the names of the regroup:
`park-kyungchan/lifecycle-platform` (formerly `agent-platform`: `ap`, the shared instructions, the engine in
`engine/`, the host's configuration in `host/`) and `park-kyungchan/academy-tools` (the public successor of
`park-kyungchan/academy-platform`, which is private, holds the history before it and takes no new work). The third,
`park-kyungchan/lifecycle-corpus`, is the repository of the corpus of design sources, whose clone is under
/root/workspace/external. The fourth, `park-kyungchan/studio`, is the music and art school's program and its
van-list page.

The top-level `visibility` map declares the expected visibility of eight repositories:
`park-kyungchan/lifecycle-platform`, `park-kyungchan/academy-tools`, `park-kyungchan/lifecycle-corpus`,
`park-kyungchan/bible-commentary-station`, `park-kyungchan/studio` and
`park-kyungchan/kcpalantir-dashboard` are `public`; `park-kyungchan/academy-platform` and
`park-kyungchan/phone-harness-workspace` are `private`. `park-kyungchan/studio` and
`park-kyungchan/kcpalantir-dashboard` became `public` on 2026-12-27 (`act-rq-66ec7260790cd820f4d3199ca35f105e`),
and secret scanning and push protection were switched on for both (read back live via `GET repos/<r>`
`security_and_analysis`). Every repository under `repositories` must stand in
`visibility`. The four repositories that stand in `visibility` alone are read with one `GET repos/<r>`
for their `visibility` comparison and never written. Each of the first three entries under `repositories` wants the
same: the four merge settings; the Actions policy
`selected` with the actions GitHub owns, no other verified creator, SHA pinning, and the patterns its
workflows use (lifecycle-platform `Swatinem/rust-cache@*`; academy-tools `Swatinem/rust-cache@*` and
`oven-sh/setup-bun@*`; lifecycle-corpus none); Dependabot alerts and Dependabot security pull requests on;
secret scanning and its push protection `enabled` for all three public repositories; and no Actions secret
(`actions_secrets` empty), since no workflow of the three reads one.
`park-kyungchan/studio` wants the same three rulesets and the Actions policy `selected` with GitHub-owned
actions, no other verified creator, SHA pinning, and no extra patterns (its workflows on `main` and open pull
requests use only SHA-pinned `actions/*`), secret scanning with its push protection as they are, and no Actions
secret. Its merge buttons and Dependabot stay unmanaged: other sessions keep stacked drafts there, and the
rulesets already allow a merge commit alone.

The protection of `main` is split into `ruleset-main-checks.json` (checks, deletion, non-fast-forward) and
`ruleset-main-pull-request.json` (the pull-request rule), both with no bypass actors (`bypass_actors: []`).
The Admin bypass (`RepositoryRole` 5, `always`) switched on in 2026-12-08 (decision D4 of `meta-opt-loop`)
was removed in answer to the user's review of 2026-12-22 (section 2.6 of the deleted `cicd-merge-lifecycle` design, kept in Git history at commit `01900565`):
`cml-drill` established that a checked merge candidate with a synced pull-request base pushes fast-forward
through the pull-request rule with the host's login and no bypass actor. Keeping the live ruleset name
`Protected main with exact native review` on `ruleset-main-checks.json` lets `github/apply` update the
existing ruleset in place via `PUT` (keeping the required checks active throughout) and create
`ruleset-main-pull-request.json` via `POST`, while `--undo-dir` records the `DELETE` of the new ruleset
followed by `PUT` of the previous combined ruleset.

The archived repositories have no entry, and nothing here compares or writes their settings:
`ontology-platform` (the engine's former repository, now `engine/`), `agent-vps-operations` (the former
operations repository, now `host/`) and `education-dc-gang-a` (an Academy module), each archived by the Lead
at the regroup cutover (step (c) of the deleted regroup cutover section of `deploy/README.md`, kept in Git history at commit `01900565`) on the user's decision of
2026-11-24, after its branches and tags were read on GitHub; and `education-problem-edit`, archived before.
An archive is undone with `gh repo unarchive`. `bible-commentary-station` is neither renamed nor archived.

## The two commands

```
github/apply --check [--repo OWNER/NAME]...
github/apply --undo-dir DIR [--repo OWNER/NAME]...
```

`--check` only reads (every call is a `GET`) and prints, per repository, each setting whose live value
differs from the files: exit 0 when every repository is `same`, 1 otherwise. For a repository that stands
in `visibility` alone it makes one `GET repos/<r>` and compares only `visibility` (`present` and
`wanted`); for an entry under `repositories` it reuses the `repos/<r>` read it already makes. A
repository that cannot be read is answered `failed` with its cause while the others are still compared.
It is the read that a drift finding uses.

`--undo-dir DIR` applies. Per repository, in the file's order: it reads; a repository with classic
branch protection on `main` is `refused` and gets no write; a repository equal to the files is `same` and
gets no write and no undo file; otherwise it writes the undo first, then only the differing settings,
then reads again and reports `applied`, or `failed` with `read_back_differs`. A failed write or read, or
a read-back that differs, stops every later write: the repositories after it are `not_run`. Visibility is
never sent (not even in a `PATCH`), is not counted in read-back, and is still shown in `differences` so
that nobody takes the run for a repair; a repository that stands in `visibility` alone gets no write at
all.

A difference that only the owner can resolve (a visibility difference, or a secret the file lists and
GitHub does not hold, "Actions secrets" below) is never written and is left out of the read-back: it alone
makes a repository `same` in an apply, as a live ruleset that no file names does, and it stops no later
repository.

`--file PATH` names another settings file (the ruleset files are read beside it). `--repo` limits the run
to the named entries (including visibility-only repositories). Exit 2 means nothing was called: `invalid_usage`, `invalid_file`,
`repository_not_listed` or `undo_dir_exists`.

The output is one JSON object on standard output:
`{"mode", "repositories": [{"repository", "result", "code", "differences": [{"setting", "present", "wanted"}], "undo"}]}`.

## Where the undo is

`DIR` must not exist; the script creates it with mode 0700. Before its first write to a repository it
writes there `OWNER__NAME.present.json` (the values it read and compares, nothing else of GitHub's
answers) and `OWNER__NAME.undo.sh`, with the bodies of its calls beside it. `bash OWNER__NAME.undo.sh`
puts back each setting the run was about to change, in the reverse order of the writes, deletes a ruleset
the run created by its new id, runs every call whatever the earlier ones answered, prints each result and
exits 1 when one failed. Read `--check` again after an undo.

## Actions secrets

`actions_secrets` lists the names of the Actions secrets a repository is to hold; an entry without it is
not read for secrets and not compared. Only names are compared: `--check` reads
`GET repos/<r>/actions/secrets?per_page=100`, which lists names and dates and never a value, and a
`total_count` above the names received is `read_failed`. Each name is one difference with the setting
`actions_secrets:<name>`: a live name the file does not list has `present` `"present"` and `wanted`
`"absent"`; a listed name GitHub does not hold has `present` null and `wanted` `"present"`. Neither has
`wanted` null, so the watch (`specs/ap/watch.md` R25) acts on both.

An apply deletes each `"absent"` name with `DELETE repos/<r>/actions/secrets/<name>`, after its other
writes. The undo is written first and holds the names it deletes and the line `a deleted value can only be
re-added by the owner`; `bash OWNER__NAME.undo.sh` prints that line for each name and calls nothing for
it. A `"present"` difference is never written: only the owner can set a value, by hand, on the
repository's settings page. A name is written as GitHub lists it: upper case, letters, digits and `_`,
not starting with a digit or `GITHUB_`.

## Who applies

Only the Lead applies, by hand, in a worktree at a merged commit of `main`, one repository at a time
with `--repo`, after `--check` showed the expected differences. Workers and verifiers run `--check` only.
No timer, workflow or `ap` verb applies these files.

The classic protection of a refused repository is removed by the Lead by hand, immediately before the
Lead's apply of that repository, and its `main` has no protection between those two calls.

## The credentials

Every credential that reaches these three repositories, and nothing else: no Actions secret is held by any
of them (`actions_secrets` is empty for each), and no deploy key is named here.

| Credential | Held by | Permissions | Expiry | Used for |
| --- | --- | --- | --- | --- |
| The Lead's App `kc-ap-lead`, id 5863852 | Its private key, in the file `units.github.lead_app.key` names; `ap` passes the path to `openssl` and never opens it | `Commit statuses: read and write`, nothing else | The key has none and is replaced from the App's page; each installation token it signs lasts one hour and reaches one repository | Posting the status `lead-review` only, on a repository where the App is installed |
| A stage token, one fine-grained personal access token per repository (lifecycle-platform, academy-tools, academy-platform, lifecycle-corpus) | The file `units.github.stage_tokens` names for that repository, read anew before each author stage; `GH_TOKEN` of that repository's implementer and fixer | `Repository access` that repository alone; `Contents: read and write`, `Pull requests: read and write`, `Workflows: read and write`, `Actions: read-only`, `Commit statuses: read-only` (and `Metadata: read-only`, added by GitHub) | The expiry set at its creation, shown on the token's page; the user writes a new token to the file before it | An author's push and its writes to its own pull request |
| The host's login (`gh` of the host, with the OAuth scope `workflow`) | The host's `gh` configuration; never given to a stage | The account's | None; the user revokes it from the account's settings | The Lead's and the user's hand work (`github/apply`, an archive, the removal of a classic protection, the pushes of (vii) below), the run's merge and update push, and the run again of a required check whose job never started (`check_not_started`) |

A stage token cannot read the check runs of a private repository (`statusCheckRollup`, `commits/<sha>/check-runs`:
a fine-grained token has no permission `Checks`), so `ap` reads the required check from the workflow runs and
jobs, which `Actions: read-only` reaches (`specs/ap/gate.md` R5), and never with the host's login instead.

`Workflows` on a stage token is also what the merge and the update push of a pull request that changes
`.github/workflows/` need, once those two calls move from the host's login to the token. `Actions` is
read-only on a stage token, so the run again of a `check_not_started` check, which writes to Actions,
stays on the host's login.

## The Lead's App and the stage tokens

What follows holds for these files and for the policy's `units.github` member (`specs/ap/policy.md` R12, `specs/ap/merge.md` R9). The paths in
the example are invented.

(i) The secrets. The user writes each secret by hand to a root-owned file of mode `0600` under
`/etc/agent-platform/credentials/`, which `specs/ap/run-limits.md` R10 hides from every stage. No agent
makes, copies or prints one.

(ii) The App. `kc-ap-lead`, id 5863852, holds the repository permission `Commit statuses: read and write`
and no other. It is installed on lifecycle-platform (it was installed on the former operations repository
too), on each before the Lead applies `ruleset-main-checks.json` and `ruleset-main-pull-request.json` there. Its one private key, from the App's page, is in the
file `units.github.lead_app.key` names. `ap` names the key by its path to `openssl` and never opens it;
each status gets a fresh installation token, which reaches the statuses of that one repository.

(iii) The stage tokens. Per repository one fine-grained personal access token: `Repository access` that
repository; `Contents: read and write`, `Pull requests: read and write`, `Workflows: read and write`,
`Actions: read-only` and `Commit statuses: read-only`, nothing else (GitHub adds `Metadata: read-only`
itself); with an expiry. `Workflows` is there for the push of a workflow change, `Actions` for reading a
run's logs and jobs, and `Commit statuses` for reading the statuses of a head. It is in the file `units.github.stage_tokens` names for that repository, and it is replaced by writing
that file again: the run reads it anew before each author stage. An implementer or a fixer of that
repository pushes and writes to its pull request with it (`GH_TOKEN`) and does not see the host's login;
no verifier holds a login or a token. A repository the policy maps and `stage_tokens` does not name keeps the host's login
for its authors and its `lead-review` until the user writes its token (after the App is installed there)
and the policy names it; `<n>.credential` in the unit's directory and `credentials` in the run's answer
show each author's credential, `token` or `host`.

(iv) The form, in the host policy's member `units`:

```
"github": {
  "lead_app": {"id": 5863852, "key": "/etc/agent-platform/credentials/invented-app.pem"},
  "stage_tokens": {
    "park-kyungchan/lifecycle-platform": "/etc/agent-platform/credentials/invented-lifecycle-platform.token"
  }
}
```

`ap review` and `ap merge` read `lead_app` when posting or revoking `lead-review`.

(v) The order, each step by the one named:

1. The user writes the secrets.
2. A unit of the former operations repository adds `units.github` to its `etc/agent-platform/policy.json`
   (the host policy's source then; it is `host/etc/` here now) and merges under the older `ap`, which installs nothing: its
   `scripts/install-etc.sh` runs `ap policy check` first, and an older `ap` refuses the member
   (`policy_invalid`).
3. Before this change merges, the Lead stops the dispatch timer (now retired).
4. After that installation the Lead runs `scripts/install-etc.sh install <the merge of step 2>` in that
   repository's clone (or `ap deliver` does: `specs/ap/deliver.md` R54 to R56), then `ap policy check`.
   The host's policy file is never edited by hand (the installer refuses
   `target_changed`).
5. One unit runs to its merge with a `lead-review` whose creator is the App.
6. Only then, per repository with the App installed and its token named in `units.github.stage_tokens`,
   `github/apply --check` and the apply. Applied earlier, or without both (`ap` posts as the App only
   there), no pull request there merges until that apply's undo script runs.

Until step 6 the watch's `settings <repository> ruleset:...` (`specs/ap/watch.md` R25) is expected for
each listed repository, and is not acted on before step 5. `park-kyungchan/academy-tools`, which
`repositories.json` also lists, is not applied in step 6: only once the App is installed on it under the
Academy's own task. Until then its finding stays, expected, and an apply there would block every pull
request of it. `park-kyungchan/academy-platform` stays in `visibility` alone. Everything else
of it is compared no more: the three rulesets, the Actions secrets, the Actions policy, the merge settings, the
Dependabot alerts and security updates. A change of any of them there opens no finding. It takes no new work, and the
Lead archives it once nothing is open there.

(vi) What a stage token still reaches: every branch and pull request of its repository, another unit's
too (a push, a close, a branch deleted, a tag created). None of that reaches `main`, which takes only a
pull request: `ap merge` posts `lead-review` on the judged head alone and lands via the merge train (`specs/ap/merge.md` R9). With `Workflows`, a stage can change a
workflow on its own branch, and that workflow runs on its push or pull request with the repository's
Actions secrets (none is wanted, "Actions secrets" above); `main` still takes only a pull
request that passes `lead-review` and the required checks.

(vii) What it does not reach: another repository and writing a commit status (it only reads them). A push
that changes `.github/workflows/` is reached with `Workflows`. For a token that lacks `Workflows`, e.g. a
repository whose token is replaced without it, such a push is refused, and the Lead pushes that branch
once from its worktree with the host's login, never forced, and runs the unit again; the unit stops
`no_pull_request` (an implementer) or `head_not_seen` (a fixer). Expected, not measured, under that same
condition: an author's push of its merge of `origin/main` after `main` gained a workflow change (the
frames order that merge first) is refused too. The run's own update (R26) pushes with the host's login,
which holds the OAuth scope `workflow`, so it is expected, not measured, not to be refused.

## Rotating the Lead App key

The Lead App's private key (`units.github.lead_app.key`, "The Lead's App and the stage tokens", (ii)) is
rotated by the owner's act; no agent mints, copies or prints it. Each step is by the one named:

1. The owner mints a new private key on the App's settings page on GitHub and downloads the file. The old
   key still works.
2. The owner installs the file at the path the host policy's `units.github.lead_app.key` names, with mode
   `0400` and the owner the credentials directory prescribes (the file's name and place do not change, so
   the policy is not edited). Only `ap review`'s `post` reads that file.
3. The owner (or the Lead on the owner's word) reads one post back on a test head: a `lead-review` status
   posted through the App on a head of a throwaway branch, then `gh api repos/<r>/commits/<head>/statuses`
   shows it with the App as its creator. A post that fails is not followed by step 4: the old key is
   still the one that works, and the file is put back.
4. The owner revokes the old key on the App's settings page. A post made afterwards still succeeds with
   the new key.
5. The owner writes in the pull request or the finding that asked for the rotation the minutes the four
   steps took, from the first to the revocation.

While the key is lost or its post fails, the train opens a finding for each merge it could not post for
(`lead_review_post_failed`, `specs/ap/merge.md` R23), and the Lead's `ap merge break-glass` under an owner
word of the class `bypass_merge` posts `lead-review` on one head at a time (`specs/ap/merge.md` R22); it
merges nothing and does not replace the required check.

## What an undo does not take back

- Alerts raised and Dependabot pull requests opened while the settings were on: they stay and are closed
  by hand.
- `PUT vulnerability-alerts` also turns the dependency graph on; the alerts it raised and the dependency
  submissions made meanwhile are not taken back by the undo's `DELETE`.
- Workflow runs refused or started under the new Actions policy, and anything a ruleset refused meanwhile.
