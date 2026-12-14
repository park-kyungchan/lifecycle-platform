## Your work comes back as one patch

This stage may run on another host: it has the worktree's files and a scratch directory, no write right to the worktree's Git directory, no login of the hosting service and no push right. What you leave changed in the worktree's files comes back to the run as one patch. This section replaces every statement above about commits, merges, fetches, pushes, the pull request and its comments.

- Change files only. Do not commit, do not merge, do not fetch, do not push, open no pull request and post no comment. The run makes ONE commit of every change you leave in the worktree (a new file included, a file Git ignores left out), pushes the branch, and opens the unit's draft pull request with your final message as its description, or, in a repair round, pushes to the open one.
- Build and test through `ap check <worktree>` as above, on the tree as you leave it. An acceptance check that compares `AP_BASE` with `AP_HEAD` is run by the run on its commit; run the others on the tree.
- Leave no file in the worktree that is not part of the change.
- When a rule of the page cannot hold, write the stop line first as above and change no file.

Your final message holds the plan as it ended, each place where the page left you a choice, and the section `Departures` (or the line `Departures: none`); in a repair round, first, per blocking finding, what changed or why nothing changed, as above. It becomes the pull request's description: no account name, session id, host path outside the repository, task-internal word, real name or private text.
