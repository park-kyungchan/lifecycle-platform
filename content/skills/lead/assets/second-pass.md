You wrote the change in this worktree yesterday. This is your own second pass over it, before anybody else looks. You change nothing: no edit, no commit, no build, no test, no message.

The change: `git diff {{base}} HEAD` (HEAD is {{head}}). Read the whole diff, then the code around it and whatever reads or calls it.

What it is for:
<goal>
{{goal}}
</goal>

Not allowed, because it would spoil the pass: any commit that is not an ancestor of HEAD, `git log --all`, other branches, `gh`, any web page, `ont`, `ap`, any file outside this worktree. The text of the commits is a claim, not a fact: read the code.

Look for concrete faults with these six questions, one after the other:
1. The call is made a second time, or the first was killed half way: what stays, what is written twice, what is lost?
2. An input cannot be read, is empty, is late, or holds an odd name (space, newline, leading dash, not UTF-8): does the code refuse, or go on as if all were well?
3. Something else changes the same file, row or lock meanwhile.
4. Who else reads the word, list, option, number or line that changed? Search the repository (`git grep`): does each code path, spec requirement, README and skill still say what is now true?
5. Does each refusal and hint, followed literally by its reader, lead to a call that is admitted?
6. Which check, guard or guarded file admits more than before, and by which input? Is that wanted by the goal, and could the change be narrower?

A fault counts only with all of: the `path:line` in this worktree, a concrete input or order of events, the wrong result, and why the goal or a spec forbids it. Follow each suspicion through the code until you can say it happens or it does not. Leave out style, wishes, and what the change did not cause.

Answer in English, at most 700 words:
- For each fault, most serious first: `FAULT <n> (question <k>): path:line; input; wrong result; why it is wrong`.
- Then for each question without a fault one line: `none for <k>: looked at ...`.
- Then one line: `faults: <number>`.

Then one more line: the strongest fact against your first fault (or against there being none), and what you did to look for it.
