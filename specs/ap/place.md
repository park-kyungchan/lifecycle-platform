# Places: a worktree goes when its work has landed, and one list of what is not in order

Purpose: `scripts/ap-place` removes a linked worktree below `/root/workspace/work` once its work has landed and nothing lies in it that lies nowhere else, and writes one list of what is half done, foreign or without a copy.
It moves nothing, ends no process, deletes no branch, fetches nothing and never passes `--force`.

## Requirements

- R1: What may go.
  A linked worktree of a repository directly below `platforms/`, `projects/` or `external/`, or up to three levels below `work/`, whose path lies below `work/`, whose status is clean, and whose head has landed on `refs/remotes/origin/main` as last fetched:
  main contains it and it does not stand on main's first-parent line, or a merge would bring main nothing although the head differs from the merge base.
  A head on the first-parent line never had a commit of its own; its worktree is `empty`, is listed and stays.
- R2: What lies in a worktree and nowhere else keeps it.
  Files in no commit: changed, staged, untracked or ignored ones, and those that the index hides (`assume-unchanged`, and `skip-worktree` when the file is there);
  of the ignored only an entry named `node_modules` and a directory `__pycache__` that holds nothing but `*.pyc` go with it.
  In its own Git directory: any name that a worktree at rest does not have (a rebase, a bisect, `modules`, `locked`), a ref of its own, a setting other than of the sparse checkout, and a commit that only its reflog or `ORIG_HEAD` knows (no ref and no reflog of a branch holds it).
  Below it: another repository, or a mount.
- R3: What forbids it from outside:
  a link that points into it or through it from another worktree or a main checkout, wherever it stands there, committed or ignored;
  a path of `held-paths.json` or `protected-worktrees.json`; a unit, cron file, `settings.json` or installed link that names it (the readers of `specs/ap/shelf.md`);
  an active hold whose effect names it or its repository, by path or by name, or a directory above one of them, up to `/root` (`work/` itself is one;
  another path in such a directory is not), or a pattern such as `wt/unit-*` below an absolute path that takes one of them in;
  a path in an effect ends at the first letter that is not ASCII, so a Korean particle may follow it;
  a process with its working directory, an open or a mapped file in it; a file, directory, `HEAD` or reflog changed in the last day.
  An active hold without an effect, or on anything but a host, keeps every worktree, and so does each of these sources that cannot be read, a repository whose worktrees or links could not be read among them;
  a worktree whose directory is not there is such a one, unless Git calls it prunable or lists it no more.
- R4: Announced first.
  `pass --from <day>` removes nothing before that day (UTC), and a worktree only when the list of a pass at least 20 hours older already held it as landed with the same head. A list that cannot be read counts as none.
- R5: The removal.
  The paths, names and holds of R3 are read once more, so that a hold set while a pass runs stops what is left of it;
  then head and status are read once more, the line `going` with path, head, branch and the command that brings it back is written to `gone.jsonl`, then `git worktree remove` runs, then the line `gone` or `failed` (with what Git said) is written.
  After a failure the pass removes nothing more and exits `1`; later passes leave that worktree at that head to a person, also when another reason kept it in between (`refused` in its row), and go on with the others.
- R6: The list, `/var/lib/agent-platform/place/list.json`: `at`, `removes_from`, `unread` (sources that could not be read) and `rows`, each with `kind`, `path` and `why`, those of worktrees also with `repository`, `branch` and `head`.
  Kinds: `half` (a worktree that has not landed or holds files in no commit, and a main checkout or clone with such files, ignored ones not counted);
  `no_copy` (a repository with branches whose tip no remote-tracking ref holds, or with stashes, and each gap that the last nightly `ap-private-copy` named;
  `copies` is in `unread` unless that run ended well or failed for its gaps alone;
  its line `in no copy, <n> named` is neither: what `host/private-copy.json` leaves out, and a home of a private program that is missing, which stands in the journal alone);
  `foreign` (a name directly in `work/` other than `AGENTS.md` and `lead` that no program of `host/programs.json` of the same checkout has as `directory` or in `also`, and a worktree outside `work/`);
  `empty`; `landed` (`why` is empty when it may go, `gone` when it went, else what keeps it).
  No row names a file. Without `pass` the program prints the list, or with `--json` its object, and writes nothing, no object into a repository either.
  A pass with something in `unread` exits `1`.
- R7: `deploy/ap-place.timer` starts `deploy/ap-place.service` daily at 21:15 UTC, after the nightly copies and before the morning mail; the service names the day of R4, and writes only below `/root/workspace` and its state directory.
  It sees the real `/tmp`, read-only: a directory hidden from it would be prunable to Git too.

## Not included

- Deleting branches, here or on GitHub; pruning entries whose directory is gone; a fetch: an old `origin/main` only delays a removal.
- A script that names a worktree's path in its text. The line in `gone.jsonl` brings the worktree back.
