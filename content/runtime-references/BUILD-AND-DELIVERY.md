# Building, checking and delivering a change

Read this when you change a repository of this host. These are the commands of the direct way, in order, and what shows that each step is done.

1. **Worktree.** `git -C /root/workspace/platforms/<repo> fetch origin`, then `git -C /root/workspace/platforms/<repo> worktree add <dir> -b <branch> origin/main`. Read the repository's own `AGENTS.md` before you change anything.
2. **Fast check.** `ap check <worktree> -- <command>` runs the tests that your change touches on a check host, and never on this one unless you pass `--here`. Exit 75 with `not_run` means that no check host was free: run it again later, or push, and let the hosted check judge. Cargo, `./check` and test suites run only this way, because this host has two processors and its provider slows it down when they stay busy. `ap check` takes the build lock itself, so do not wrap it, `./check` or an installer in `flock`. Do not delete the lock, the shared build directories or the Cargo cache. Run the tests of what you changed once, and again only after a repair; the hosted check runs the whole suite. Repeat a test that passed, measure, or compare old with new only when the order asks for it. For a fault that is hard to reproduce, and for a change that is hard to undo, check as much as it needs.
3. **Pull request.** Run the change once, on a copy where it writes; then push the branch and open one pull request with a line `Ran:` that says what it showed. The full suite runs on GitHub as the required check `rust`; `gh pr checks <n> --watch` waits for it. When it fails, read `gh run view <run> --log-failed` and push a new commit. Never force-push, and never change a workflow, a check or a ruleset to get a pull request through.
4. **Review.** One fresh Opus 5.6 run that did not write the change, not below the author in `reviews.rank`, reads the finished diff, with the goal and the repository's `REVIEW.md`; a guarded change written by Opus also needs the owner's word for that pull request. `/root/.agents/skills/lead/scripts/lead-review` runs it and records it for this head; the skill `lead` says which effort fits. Answer every review thread on GitHub; only the owner resolves one.
5. **Merge train.** `ap merge request < request.json` with `repository`, `pull_request`, `head`, `agent` and `session`. It refuses a head whose check has not passed or that has no accepting review. `ap merge status --text` shows the queue. Do not merge around the train.
6. **Delivery.** After the merge, `ap deliver` installs `ap`, the engine, the schema, `content/` and the host configuration of `lifecycle-platform` without a call from you. Read the result in `/var/lib/agent-platform/deliver/last.json`. `academy-platform` is installed by hand with its `scripts/deliver-host.sh`, and `--undo` takes it back. By hand, install only from a clean checkout of a merged commit, with the way back ready. The policy file and other host configuration change the same way, in `host/`, and never in `/etc`. Before a time in which nothing may change, a Lead sets a window with `set_suppression` (`scope` and `target` `host`, `starts_at` 30 minutes before, `until_at` one hour after the planned end, `reason`, `finishing`: `false`). End it with `end_suppression` (`suppression`, `end_reason`) as soon as the time is over, because a row that only runs out becomes an urgent item. `ap deliver` with `by` passes. `scripts/deliver-host.sh` of `academy-platform` does not ask, so read `ont fn sql_active_suppressions <<< '{"parameters":{"scope":"host"}}'` before you run it.
7. **Use.** Run it once for real and say what it showed. Then remove your own merged worktree, without `--force`, and its branch.

Each step proves only itself: a merged commit is not installed yet, and a session that is already running keeps the instructions and the `ont` server that it started with. After a delivery that changes `content/`, the session that asked for it reads the installed files again before its next act. When an installation has an uncertain end, read the target before you try again.

## Changing these instructions

Edit `content/` in a worktree, never the installed files in `/root/.agents/`. Then run the check of the text:

```bash
python3 -I -B ci/check-content.py
```

`specs/content/agents-file.md` says what must always hold. State a fact once, and point to the command that prints it when it can change. A removed rule about safety, the user's authority or review needs the refusal that replaces it, shown by a planted violation, or a reason, in the pull request.
