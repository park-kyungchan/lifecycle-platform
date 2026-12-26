# Building, checking and delivering a change

Read this when you change a repository of this host. These are the commands of the direct way, in order, and what shows that each step is done.

1. **Worktree.** `git -C /root/workspace/platforms/<repo> fetch origin`, then `git -C /root/workspace/platforms/<repo> worktree add <dir> -b <branch> origin/main`. Read the repository's own `AGENTS.md` before you change anything.
2. **Fast check.** `ap check <worktree> -- <command>` runs the tests that your change touches on a check host, and never on this one unless you pass `--here`. Exit 75 with `not_run` means that no check host was free: run it again later, or push, and let the hosted check judge. Cargo, `./check` and test suites run only this way, because this host has two processors and its provider slows it down when they stay busy. `ap check` takes the build lock itself, so do not wrap it, `./check` or an installer in `flock`. Do not delete the lock, the shared build directories or the Cargo cache. Run the tests of what you changed once, and again only after a repair; the hosted check runs the whole suite. Repeat a test that passed, measure, or compare old with new only when the order asks for it. For a fault that is hard to reproduce, and for a change that is hard to undo, check as much as it needs.
3. **Pull request to install.** Push once (`Ran:` line) and run `/root/.agents/skills/lead/scripts/road <n> --repo <owner/name> --intent <key> --goal-file <file> --author-model <model> --session <id> --agent <name>`. It drives check, review, train and install and prints one JSON answer (exit 0 `installed`/`landed`, 1 work, 3 wait/room/word). Never force-push or alter workflows, checks or rulesets. It calls:
   - Check & review: `gh pr checks <n> --watch` (`gh run view <run> --log-failed` on failure); `/root/.agents/skills/lead/scripts/lead-review` (fresh Opus 5.6 not below author in `reviews.rank`, against `REVIEW.md`; guarded Opus needs owner's word; only owner resolves threads).
   - Merge train: `ap merge request < request.json` (`repository`, `pull_request`, `head`, `agent`, `session`); `ap merge status --text` shows the queue. Do not merge around it.
   - Delivery: `ap deliver` installs `lifecycle-platform` after merge (`/var/lib/agent-platform/deliver/last.json`); `academy-platform` uses `scripts/deliver-host.sh` by hand (`--undo` reverts). Change policy/host config in `host/`, never `/etc`.
7. **Use.** Run it once for real and say what it showed. Then remove your own merged worktree, without `--force`, and its branch.

Each step proves only itself: a merged commit is not installed yet, and a session that is already running keeps the instructions and the `ont` server that it started with. After a delivery that changes `content/`, the session that asked for it reads the installed files again before its next act. When an installation has an uncertain end, read the target before you try again.

## Changing these instructions

Edit `content/` in a worktree, never the installed files in `/root/.agents/`. Then run the check of the text:

```bash
python3 -I -B ci/check-content.py
```

`specs/content/agents-file.md` says what must always hold. State a fact once, and point to the command that prints it when it can change. A removed rule about safety, the user's authority or review needs the refusal that replaces it, shown by a planted violation, or a reason, in the pull request.
