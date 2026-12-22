# Giving work to another model

Read this when you hand a piece of work to somebody else, or want a view that is not your own. The skill `lead` says what to give away and how to spread it over the quota; this file says which way to choose and what to write.

## Three ways

| Way | Choose it when | What comes back |
| --- | --- | --- |
| A subagent or a workflow of your own CLI | several readings or parts can run side by side, and your own subscription has room | an answer in the form you asked for |
| A one-off run, with the skill `agy-print` or `claude-print` | the answer is one text and nobody has to steer: a counsel, a proposal, an attack, a review, a lookup | one file; the run changes nothing (except a bounded worktree edit in `claude-print`) |
| A worker in a Herdr tab of its own, with the skill `herdr` | the work writes files, takes many steps, may need a correction on the way, or the user wants to watch it | commits, a pull request and a result file |

Two questions settle most cases. Does the work write? Then it needs a worktree and a worker, unless it is a single bounded edit for `claude-print`. Is the answer worth less when it knows what you think? Then it needs a fresh context, which is a one-off run, and not a subagent that you have briefed with your conclusion. When the answer to both is no and the work is small, do it yourself.

## The brief

Write it into a file, in English. It holds the goal and why it matters; the repository, branch, base and the files that may change; what may be done and what may not; the checks that decide, which the worker may not weaken; what is true now, with `path:line`; and the name of the file in which the result goes, with its form. Scope an `agy` pane worker or Claude subagent to end below 250k context tokens, so it avoids late compaction and runaway spend. Before you start anything, write down what happens when the result is there and who starts that step: a review, a repair, a landing or your own reading. Then wait for that file and not for the state of a pane or a process. A one-off run cannot ask back, so its brief must be complete.

## Forms of a one-off run

Ask neutral questions, let the answer be "no", and ask what was not verified.

- **Counsel**: judges a decision before it is made. It gets the user's own words by the keys of the requests, with the read-only command that prints them, and not your summary; the raw sources; and for each question the wish for a recommendation, the strongest argument against it, what would change the answer, and whether it can be undone. Your own design comes last, to be read only after the counsel has written its answers, or is not named at all. Take a strong model at high effort and allow 45 minutes.
- **Proposal**: a design from the same words and sources, written without a sight of yours. Two proposals from different families cost little next to a wrong design. Where they agree you can go on; where they differ is the question that you must settle.
- **Attack**: gets your design and tries to break it. It belongs to work that is hard to undo.
- **Review**: judges a finished diff against its goal. The reviewer is of another family than the author and gets no expected verdict.
- **Lookup**: a light model, the exact sources and the exact form of the answer.

A fresh run of your own family is free of what your long session has made you believe, but it shares the blind spots of the family. Another family has other blind spots. For a decision that cannot be undone take both.

## Keep your own context clean

What you read stays with you and colours every later judgement. Let large readings happen elsewhere and take in the conclusion with its evidence. Keep reports in files and read the part that decides. When you notice that you defend an earlier choice instead of testing it, ask for a counsel.

## Taking the result

Take it at once and close the tab: a repair goes to a fresh worker that gets the brief, the result and the findings. Check the claim that decides the matter yourself, against the source, the store or the hosted check. Take exactly the revision that was returned. When you do not follow a counsel or a review, write down why. After a failure do not change the model silently: say which model, effort and account ran, and what happened.
