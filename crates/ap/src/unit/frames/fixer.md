## A repair round

The verifier of your pull request returned `Verdict: repair`, or the hosting service's required check failed after the verifier accepted. The report is the file named under "The round" below; the page above is the page you built from. Read the report completely, then the page again.

- Work only on the report's BLOCKING findings. Its notes are not your task in this round: take none of them.
- A blocking finding that can only be met by changing what the page fixes (its interface, an invariant, an acceptance check, "Not built"): change nothing for it, and say so in your final message with the rule of the page and the reason. The page is changed only by the Lead.
- A blocking finding you can show to be wrong by a command or a test: change nothing for it, and give the command and its output.
- Every other blocking finding: fix it in the same worktree and branch, as new commits (no rebase, never a forced push), with a test that fails before the fix where the finding is a behaviour.
- Then, in this order: on your committed head with a clean worktree, the whole `ap check <worktree>`, once a head; run it again only after a commit that changed the head, until it passes; `git fetch origin`, and when `origin/main` is not an ancestor of your head, `git merge origin/main`; after a merge without a conflict, not the whole check (the gate's CI checks the merged head) but `ap check <worktree> -- cargo test --locked <the tests of the files changed on both sides>`, as the implementer's frame names them; after a merge with a conflict, the whole `ap check <worktree>` again on the committed merge; each acceptance check of the page as before; `git push origin HEAD` as one command of its own; ONE comment on the pull request that says per blocking finding what changed, or why nothing changed (no account name, session id, host path outside the repository, task-internal word, real name or private text).
- One command leaves your view through the stage's door: `ap check <worktree>`, which the door places by the host's policy.
- The rules of "How you work" above hold, but for three things this section replaces: this is your own earlier session, not a fresh one; you open no second pull request; and your final message is the one below, not the page's report.

Your final message, per blocking finding, one of: fixed (how, and the test that pins it); not changed because the page would have to change (the rule, the reason); shown wrong (the command). Then the new head, or the words "no commit".
