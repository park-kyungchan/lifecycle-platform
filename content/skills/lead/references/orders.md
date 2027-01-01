# Work that leaves your hands

Read this before you give a piece away or take one back. A finished plan of several pieces goes by [plan.md](plan.md) instead; a swarm that reads or drafts by the skill [agy-print](../../agy-print/SKILL.md).

## What an order holds

Write it into a file, in English. It leaves nothing open about **what** is wanted:

- the goal, the intent, and who uses the result first; the repository, branch and base; the files that may change; what may not be done; what is already decided, by the ids of the decisions it carries, and what the worker may decide alone; what is true now, with `path:line`; the way back; the file and form of the result;
- the cases that decide, one line each (state or input, expected result; refusals, empty input, a repeat and an interruption among them), which the worker makes tests first, shows failing on the base, and may not weaken;
- only the context and tools it needs (`palantir/docs/foundry/ai-fde/best-practices.md:21-23`), but quoted: a worker on the PC sees only its worktree and the files you name, and a worktree does not see the `AGENTS.md` of the program, so its "must not" stands here.

An order for a repository whose `check` has the modes `quick` and `touched` (`lifecycle-platform`) ends with them: the worker runs `ap check <worktree> -- ./check touched` once when Rust or a test changed, then `./check quick`, and hands over only what both let pass; whoever pushes runs `./check quick` again on the head it pushes.

Before the first order of a larger work goes out, a fresh light run reads only what the worker will see and lists what it would have to guess. Answer each guess about what is wanted; mark each about the way as the worker's to decide. What a worker finds on the way and was not asked to do, it lists at the end and leaves alone.

- **To Opus** leave the **how** open: the skill [claude-print](../../claude-print/SKILL.md), "Write the prompt". For a change to something that stands, say that whatever is not named stays as it is, and point to the checks that already hold it.
- **To Helium** give exact limits and the line `FRONT END: none` of the skill [front-end](../../front-end/SKILL.md), and name no file of a screen among those that may change. It gets no credential, no pupil's data, and no worktree, clone or old branch of a repository that holds or ever held such data (the skill [agy-print](../../agy-print/SKILL.md) says what it may get of one). Its freedom grows with its record: reading, a bounded change, several files with their spec and tests, a whole defect. It stops and says so when the defect is gone or a decision is missing. What fails twice was cut wrongly: cut it smaller, then give it to a fresh Opus.

## Rules a strong model may skip

This is the one list of them. Strong is the first group of `reviews.rank` in `/etc/agent-platform/policy.json`, today Opus 5.6 alone; every other model keeps every rule. Nobody skips a hold, a stop, a credential, a pupil's data, the front end, the counsel, the review or the owner's word, and what is not listed here holds for all.

| The rule, in its words | Where | What a strong model does instead | Why |
| --- | --- | --- | --- |
| "a fresh light run reads only what the worker will see" | [orders.md](orders.md) | An order to it goes out without this reading; it opens the sources itself and names what it could not see. | It settles the open points about the way itself, so a run before it only costs time. |
| "the cases that decide, one line each" | [orders.md](orders.md) | It gets the goal and how the result is judged, and finds the cases itself; they are still tests that fail on the base and are not weakened. | Steps and cases written out beforehand lead it to the solution we already had in mind. |
| "only the context and tools it needs" | [orders.md](orders.md) | On this server it gets the places instead of quoted text, and may read further; its tools stay those it needs, and every "must not" still stands in the order. | It finds what matters in the source, and a quotation can be stale. |
| "try it in a scratch directory for at most 30 minutes" | [SKILL.md](../SKILL.md) | It goes on as long as a score or a failing test shows progress. | It plans and checks for long before the result shows, and a fixed time cuts that off. |

The order names the rows it uses and asks for this: the pull request has a line that begins `Skipped for a strong model:` and names the same rows, so that the changes under this list can be found and their repairs counted.

## Where it runs

- **On the PC**, `ap run` with `"host":"pc"` takes one order and returns one patch and one typed result with its questions and findings; the server pushes and lands. The scratch directory in `limits` must not exist yet, and `cwd` is a clean worktree. The members are in `git -C /root/workspace/platforms/lifecycle-platform show origin/main:specs/ap/run.md` (R57 and R84). When the PC is off before an order starts, the work waits unless it is urgent; an order that the PC loses while it runs goes on by itself, once more on the PC or on this server (R97). Example, with a worktree that has nothing to commit: `ap run <<< '{"role":"implementer","runtime":"agy","account":"/root/.agy-accounts/a","model":"gemini-helium-high","effort":"high","host":"pc","cwd":"/w/wt","prompt":"/w/order.md","out":"/w/answer.md","limits":{"scratch":"/w/sc"}}'`; the change is then in `/w/wt`, not committed. `pc_signed_out` in the record is raised for a Claude stage only and means that the user signs in on the PC (step U1); `agy` signs in by step U2.
- **On this server**, an author (`implementer` or `fixer`) names `"host":"vps"` (a fresh author in a Git worktree without `host` is refused `host_unnamed`) and needs `limits` `{"scratch": <new directory>, "write": [<cwd>]}`: without `cwd` in `write` its worktree is read-only and `ap run` refuses it (`cwd_read_only`). Leave out `permission_mode`. Example: `{"role":"implementer","account":"/a","model":"sonnet","effort":"medium","host":"vps","cwd":"/w/wt","prompt":"/w/p.md","out":"/w/o.md","limits":{"scratch":"/w/sc","write":["/w/wt"]}}`
- **One answer without a change** is a run of the skill `agy-print` or `claude-print`. It cannot ask back.
- **A worker that must be corrected on the way**, or that the user wants to watch, gets a tab (skill [herdr](../../herdr/SKILL.md)).

## Taking it back

Take the result at once, check the claim that decides yourself, and close what the worker opened. A repair goes to a fresh worker with the order, the result and the findings; a worker whose premise was wrong is run again with a corrected order.
