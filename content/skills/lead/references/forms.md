# The forms a Lead uses

Read the part you need, when you need it. The skill `lead` says when to use each.

## An order

Write it into a file, in English: the goal and who uses it first; the repository, branch and base; the files that may change; what may not be done; what is already decided, and what the worker may decide alone; the cases that decide, one line each (state or input, expected result; refusals, empty input, a repeat and an interruption among them), which the worker makes tests first (for a swarm they stand in the plan already), shows failing on the base, and may not weaken; what is true now, with `path:line`; and the file and form of the result. Give only the context and tools it needs (`palantir/docs/foundry/ai-fde/best-practices.md:21-23`), but quote the corpus passages it rests on: a worker on the PC sees only its worktree and the files you name.

- **No open question.** The order names the ids of the decisions it carries (`r<N>-answers.md`), and the plan gives every id a step or "not built". Before the first order of a plan goes out, a fresh light run reads only what the worker will see and lists what it would have to guess. Answer each guess about what is wanted; mark each about the way as the worker's to decide.
- **A score instead of steps.** Where the way is not known, give the goal, how it is scored, the time, and what must stay the same, and leave the way open: steps written out beforehand keep a strong model from the better one (`anthropic/writing/blog/getting-the-most-out-of-opus-5-6.md:87-115`). Attach a drawing or a screenshot instead of describing it, and where there are several sources, ask what in them does not match. For a change to something that stands, say that whatever is not named stays as it is, and point to the list of checks that already holds.
- **What it finds on the way** and was not asked to do, it lists at the end and leaves alone.
- **A front end or a way to present something** follows the skill [front-end](../../front-end/SKILL.md): Opus 5.6 alone designs, builds, repairs and judges it. An order to any other model holds the line `FRONT END: none` of that skill and names no file of a screen among those that may change; an order that needs both is cut in two.
- **On the PC**, `ap run` with `"host":"pc"` takes one order and returns one patch and one typed result with its questions and findings; the server pushes and lands. The scratch directory in `limits` must not exist yet, `cwd` is a clean worktree, and a worker whose premise is wrong stops and says so: run it again with a corrected order. A worker stages, and its freedom grows with its record (`palantir/docs/foundry/ontology/why-ontology.md:124`). The members are in `git -C /root/workspace/platforms/lifecycle-platform show origin/main:specs/ap/run.md` (R57 and R84). When the PC is off, the work waits unless it is urgent. Example, with a worktree that has nothing to commit: `ap run <<< '{"role":"implementer","runtime":"agy","account":"/root/.agy-accounts/a","model":"gemini-helium-high","effort":"high","host":"pc","cwd":"/w/wt","prompt":"/w/order.md","out":"/w/answer.md","limits":{"scratch":"/w/sc"}}'`; the change is then in `/w/wt`, not committed. `pc_signed_out` in the record is raised for a Claude stage only and means that the user signs in on the PC (step U1); `agy` signs in by step U2.
- **On this server**, an author (`implementer` or `fixer`) names `"host":"vps"` (a fresh author in a Git worktree without `host` is refused `host_unnamed`) and needs `limits` `{"scratch": <new directory>, "write": [<cwd>]}`: without `cwd` in `write` its worktree is read-only and `ap run` refuses it (`cwd_read_only`). Leave out `permission_mode`. Example: `{"role":"implementer","account":"/a","model":"sonnet","effort":"medium","host":"vps","cwd":"/w/wt","prompt":"/w/p.md","out":"/w/o.md","limits":{"scratch":"/w/sc","write":["/w/wt"]}}`
- **One answer without a change** is a run of the skill `agy-print` or `claude-print`. It cannot ask back.
- **A worker that must be corrected on the way**, or that the user wants to watch, gets a tab (skill `herdr`).

Take the result at once, check the claim that decides yourself, and close what the worker opened. A repair goes to a fresh worker with the order, the result and the findings.

## A run that judges

Ask neutral questions, let the answer be "no", ask what was not verified, and never name the verdict you expect. How a prompt for Opus 5.6 is written stands in the skill [claude-print](../../claude-print/SKILL.md).

- **Counsel**, once over a whole work: one fresh Opus 5.6, `ap-adhoc-run --runtime claude --model opus --effort high --task design --role counsel`, with its own `--trace-id` and `--out`, a `--timeout` of about 1800 (the default for `claude` `design` `counsel`) and a `--read-dir` for each source. The user's prompts are incomplete, and you see your work from inside. So the run gets the work, not your question, and finds by itself what is missing. The prompt holds, in this order: (1) that it is independent, took no part, that nobody tells it what is thought to be the problem, its time budget, and that nobody will answer questions; (2) the work in five lines: for whom, what it is for, what is true now, the next date; (3) the user's words themselves, all of this work (such a run cannot run a command that prints them), and the intent and purpose behind them; (4) the raw facts: what ran, waited and failed, its cost, the open pull requests, the code and rules with their paths, never your summary; (5) the steps: follow one real case from the wish to its first use, and one failure, through all parts, and look at each crossing; say what will hurt the user most and which guard was never seen to work; say where time, money and his attention go without bringing the work nearer; write that down first; (6) the answer: the one change that helps the whole most; at most five findings, the gravest first, each with its proof, what happens if nothing is done, the smallest step, who does it, and what to stop in exchange; what in the sources does not match; what it could not check. Set no word limit; ask for the finding that would change the decision first. The runner itself asks the run for small tool outputs (`anthropic/writing/blog/getting-the-most-out-of-opus-5-6.md:473-481`); pass `--full-read` when the work is hard to undo or a source has to be read in full. Your own view is not in the prompt; afterwards you strike out what you already knew. Check each claim at its source, and write down what the counsel changed and, where you do not follow it, why.
- **When the counsel is missing or speaks against you**: without quota for it, say so and go on only with what can be undone; no other family replaces it. A loss that happens now is stopped first. Where it differs from you, find the fact you differ on and read it; count no votes and ask no third. If no fact settles it, take the way that is easier to undo and write down why; a question of the goal goes to the user, with both sides.
- **Proposal**: a design from the same words and sources, without a sight of yours. Where two proposals differ is the question to settle.
- **Attack**: the design or the change, to be broken by counterexamples and by running it.
- **Review**: the finished diff against its goal and the `REVIEW.md` of the repository. These always block: loss or exposure of data, an effect that cannot be undone and has no guard, a new way to gain an effect, a credential or a way around a limit, and a check that was weakened. Anything else blocks only when a command or a test shows it and a real caller reaches it.

For an act that cannot be undone, a second fresh Opus attacks the design and Helium checks its facts one by one.

## The interview

For a new want, or when he changes the goal, follow the skill [interview](../../interview/SKILL.md): it has the rounds of intent, design and plan. An order that can be undone and leaves no question open starts at once.

## An intent and its criteria

`ap intent` with `op` `draft`; the fields are in `git -C /root/workspace/platforms/lifecycle-platform show origin/main:specs/ap/intent.md`. A criterion measures the use of the result: what is counted, out of how many, over which period, today's value, and what keeps the number honest. While the user is away, `op` `assume` lets work go on that can be undone.

Ask for the confirmation of an intent, and for the acceptance of an act that cannot be undone, as a message that the user types, never through a question dialog, because only typed words are recorded. A change of the outcome or the criteria needs a new confirmation.

## A design

It answers from facts read today: what is true now and where that is shown; who uses it first; what exists and is reused; what was decided and which options were rejected, "do not build it" among them; what must stay true and which check shows it; the order of landing, the way back of each step, and the point after which there is none. A change of the Ontology follows the skill `ontology-engineering`.

## A decision

`record_decision` takes the statement, the reason and the basis. When later work depends on it, add `expected` (the command that reads the result, with today's value), `undo` and `due_at`, at most two weeks away. `set_decision_expectation` adds the three afterwards. Somebody who did not take the decision judges it with `judge_decision`, and a failed one changes something.

## An approval, a stop, a finding

- "Proceed" and "기본대로" (reading: "take the defaults") cover work that can be undone, and make no standing rule. A question from the user is not a decision.
- Where the store guards an act, record the user's word first: `grant_owner_word` from the message that names this act and this target, then the act, once, then `use_owner_word` (not for the words of a same-family review or a weakened gate, below, which are read and not used up). `lift_hold` and `start_install` take the word themselves.
- A same-family review under `routing.cross_family: true` (unused on this host, where `cross_family` is `false`): when the owner names the pull request, `grant_owner_word` of the class `bypass_merge` with the target `<repository>#<n>[,<n>...][;<repository>#<n>[,<n>...]...]:same_family_review` (at most 10 numbers in all), from a message that the owner typed, then `lead-review --author-model <model> --owner-word <key>`. It holds 24 hours for those pull requests and opens nothing else; it does not lift `reviews.models` or `reviews.rank`; it is read, not used up, so there is no `use_owner_word` after the first look. Under `routing.cross_family: false`, a fresh Opus 5.6 review of a `pull_request` needs no owner word before it starts only when every changed path matching `units.approval.guarded` (or `ci/gate-files.json` when no list exists) is also matched by the R15 union of `ci/gate-files.json` at its base and fetched `origin/main`, and a change that the reviewer reports as weakening a gate file needs the owner's word for that head (below); any uncovered guarded path (including when no list exists, it cannot be read or refreshed, or the repository is unmapped) still needs the owner's word for that pull request (target `:same_family_review`).
- A wanted weakening of a gate file, when the owner names the pull request and its head: `grant_owner_word` of the class `bypass_merge` with the target `<owner/name>#<n>@<40 hex>:weakened_gate` (matching the reviewed head), from a message that the owner typed, then `lead-review --author-model <model> --gate-word <key>` (or, if the review already ended as `word` with exit `3`—it counts as a repair, as before—`lead-review <n> ... --admit <report> --gate-word <key>` without another model call). It holds 24 hours for that head alone; it is read, not used up, and the kept report keeps the `yes`.
- Past the repair cap of a pull request without a unit (3 or more repairs): pass `lead-review --again "<key>: <reason>"` naming a newer user request or a delegated decision (`specs/ap/review.md` R7).
- On a stop, end the running effects first. In the same step read that each one has stopped and how far it got: finish no batch and undo nothing. If the stop covers a machine or a service, that one connection is your last use of it. Then set a hold with `set_hold`: on the host (`pc` or `cloud`) when the stop covers a machine, because only that keeps `ap run` and `ap check` away from it, else on the intent or unit it belongs to, so that it does not outlive the work unnoticed. Tell the workers and confirm that they have stopped. Report what stopped, how far each got and what you could not verify, and only after that change the plan. The store checks only the record of an approval: whether the user really named this act and this target is your judgement.
- Every finding is fixed, planned (`plan_finding_as_intent`), or dismissed with a reason (`dismiss_finding`). It is closed (`close_finding`) only when two light models, each in a run of its own that does not see the other's answer, both judge it resolved, and dismissed only when two such runs both judge that it needs no repair; when they differ it stays open (the owner, 2026-12-23 and 2026-12-24). A detector still closes what it opened itself.

## Words that are easily misread

- `메모리` (reading: "memory"): objects of the store, or the private memory of a CLI. Ask which one.
- `온톨로지` (reading: "ontology"): objects, links and actions as Palantir means them, not a taxonomy.
- `수업 세션` (reading: "class session"): a session that is teaching now. Never type into it and never close it.
- `라우팅` (reading: "routing"): which file a reader is sent to, or which model a task goes to.
- `컷오버` (reading: "cutover"): moving live consumers to the new thing, after checking each consumer and the way back.
- `지표` or KPI (reading: "indicator"): write it as a criterion.

## A specification rule

Before the commit run `python3 ci/check-spec-trace.py --wrap`: it breaks the long lines that this change brings after their sentences, and no other line. A rule then shows only its changed sentences in the next diff, and two branches on one rule seldom conflict.
