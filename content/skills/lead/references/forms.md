# The forms a Lead uses

Read the part you need, when you need it. An order and what comes back stands in [orders.md](orders.md).

## A run that judges

Ask neutral questions, let the answer be "no", ask what was not verified, and never name the verdict you expect. How the prompt is written and the run started stands in the skill [claude-print](../../claude-print/SKILL.md).

- **Counsel**, once over a whole work (`--task design --role counsel`, a `--read-dir` for each source). His prompts are incomplete, and you see your work from inside, so the run gets the work and not your question, and finds by itself what is missing. Give it: his words themselves, all of this work, and the purpose behind them; the raw facts (what ran, waited and failed, its cost, the open pull requests, the code and rules by their paths; save what a command prints into a file it can read), never your summary, view or doubts; what a bad outcome would cost, what must stay the same, the next date, its time budget, and that nobody will answer questions. Prescribe no steps, no number of points and no length (`anthropic/writing/blog/getting-the-most-out-of-opus-5-6.md:87-115`). Ask it to follow one real case from the wish to its first use, and one failure, through all parts; to say that the question is the wrong one or the work not worth doing, if so; what in the sources does not match; what it could not check; and to lead with what would change the decision most. Pass `--full-read` when the work is hard to undo or a source has to be read in full. Afterwards check each claim at its source, and write down what the counsel changed and, where you do not follow it, why.
- **When the counsel is missing or speaks against you**: without quota for it, say so and go on only with what can be undone; no other family replaces it. A loss that happens now is stopped first. Where it differs from you, find the fact you differ on and read it; count no votes and ask no third. If no fact settles it, take the way that is easier to undo and write down why; a question of the goal goes to the user, with both sides.
- **Proposal**: a design from the same words and sources, without a sight of yours. Where two proposals differ is the question to settle.
- **Attack**: the design or the change, to be broken by counterexamples and by running it. For an act that cannot be undone, a second fresh Opus attacks the design and Helium checks its facts one by one.
- **Review**: the finished diff against its goal and the `REVIEW.md` of the repository. These always block: loss or exposure of data, an effect that cannot be undone and has no guard, a new way to gain an effect, a credential or a way around a limit, and a check that was weakened. Anything else blocks only when a command or a test shows it and a real caller reaches it.

## Looks

- **Every pull request gets one look**: [lead-review](../scripts/lead-review) `<n> --intent <key> --goal-file <file> --author-model <model>`. It takes the effort from the size and the paths; `--effort` wins. Say in the goal what would hurt and when to stop. Read the diff yourself where it guards something or is hard to undo.
- **Before that look**, only for what is hard to undo or a guarded file, never on a front end, and never on a repository that holds or ever held pupils' data, [second-pass](../scripts/second-pass): mend what blocks, note the rest. Its answer is advice; an empty or cut one means not looked at.
- **A finding that blocks** is never put off: mend it, or take that part out. First ask whether the code or the rule is wrong, and which case the design does not know. After a repair only the repair is read again (`--since` the head that got the verdict "repair"); what still blocks then is taken out, or the change is closed. A new finding then blocks when the repair brought it in, or for loss or exposure of data, an effect that cannot be undone and has no guard, a new right, a way around a limit, or a weakened check. Every other finding goes on a list `later:`.
- **Past the repair cap** of a pull request without a unit (3 or more repairs): pass `lead-review --again "<key>: <reason>"` naming a newer user request or a delegated decision (`specs/ap/review.md` R7).
- **A weakened gate file** ends the look as `word` with exit 3, which counts as a repair, while it waits for the owner's word. When the owner names the pull request and its head: `grant_owner_word` of the class `bypass_merge` with the target `<owner/name>#<n>@<40 hex>:weakened_gate` (matching the reviewed head), from a message that the owner typed, then `lead-review <n> ... --admit <report> --gate-word <key>` records the accept without another model call; before a look, `lead-review --author-model <model> --gate-word <key>`. It holds 24 hours for that head alone; it is read, not used up, and the kept report keeps the `yes`. Several pull requests may be put to him as one block of such lines (`[<name> ]<n> (<h>) 승인, gate 변경 포함` or `[<name> ]<n> 승인 <h>, gate 변경 포함`, `specs/ap/review.md` R18), granted as one word with the list as its target.
- **A guarded path that no gate list covers** needs the owner's word before the look starts, also when no list exists, it cannot be read or refreshed, or the repository is unmapped; `lead-review` then refuses with `review_same_family` and names the target. When the owner names the pull request: `grant_owner_word` of the class `bypass_merge` with the target `<repository>#<n>[,<n>...][;<repository>#<n>[,<n>...]...]:same_family_review` (at most 10 numbers in all), from a message that the owner typed, then `lead-review --author-model <model> --owner-word <key>`. It holds 24 hours for those pull requests and opens nothing else; it does not lift `reviews.models` or `reviews.rank`; it is read, not used up. Where `routing.cross_family` is `true` (`false` on this host), every review by the author's own family needs it.

## An intent and its criteria

`ap intent` with `op` `draft`; the fields are in `git -C /root/workspace/platforms/lifecycle-platform show origin/main:specs/ap/intent.md`. Its `directory` is that of the program and never `/root/workspace/work` itself, because the shelf moves nothing below the directory of an open intent. A criterion measures the use of the result: what is counted, out of how many, over which period, today's value, what keeps the number honest, one case that passes and one that fails. One criterion is the first use. While the user is away, `op` `assume` lets work go on that can be undone.

Ask for the confirmation of an intent, and for the acceptance of an act that cannot be undone, as a message that the user types, never through a question dialog, because only typed words are recorded. A change of the outcome or the criteria needs a new confirmation.

## A design

It answers from facts read today: what is true now and where that is shown; who uses it first; what exists and is reused; what was decided and which options were rejected, "do not build it" among them; what must stay true and which check shows it; the order of landing, the way back of each step, and the point after which there is none. A change of the Ontology follows the skill `ontology-engineering`.

For what is hard to undo the rules of the specification land first, alone, as `[draft]`, accepted by a fresh Opus 5.6 that did not write them; the pull request with the code removes `[draft]` and brings the tests. All else: rules and code in one. A rule that the code shows to be wrong is corrected first, alone. Before the commit run `python3 ci/check-spec-trace.py --wrap`: it breaks the long lines that this change brings after their sentences, so that a rule shows only its changed sentences in the next diff.

## A decision

`record_decision` takes the statement, the reason and the basis. When later work depends on it, add `expected` (the command that reads the result, with today's value), `undo` and `due_at`, at most two weeks away. `set_decision_expectation` adds the three afterwards. Somebody who did not take the decision judges it with `judge_decision`, and a failed one changes something.

## An approval

- "Proceed" and "기본대로" (reading: "take the defaults") cover work that can be undone, and make no standing rule. A question from the user is not a decision.
- Where the store guards an act, record the user's word first: `grant_owner_word` from the message that names this act and this target, then the act, once, then `use_owner_word` (not for the two words under Looks, which are read and not used up). `lift_hold` and `start_install` take the word themselves.
- The store checks only the record of an approval: whether the user really named this act and this target is your judgement.

## A stop and a freeze

- On a stop, end the running effects first. In the same step read that each one has stopped and how far it got: finish no batch and undo nothing. If the stop covers a machine or a service, that one connection is your last use of it. Then set a hold with `set_hold`: on the host (`pc` or `cloud`) when the stop covers a machine, because only that keeps `ap run` and `ap check` away from it, else on the intent or unit it belongs to, so that it does not outlive the work unnoticed. Tell the workers and confirm that they have stopped. Report what stopped, how far each got and what you could not verify, and only after that change the plan.
- A freeze is a hold on the host whose `effect` names its paths and whose `until` has a day. The store also accepts an empty effect, or a hold on a finding, and either one stops the whole shelf.

## A finding

Every finding is fixed, planned (`plan_finding_as_intent`), or dismissed with a reason (`dismiss_finding`). It is closed (`close_finding`) only when two light models, each in a run of its own that does not see the other's answer, both judge it resolved, and dismissed only when two such runs both judge that it needs no repair; when they differ it stays open (the owner, 2026-12-23 and 2026-12-24). A detector still closes what it opened itself.

## Words that are easily misread

- `메모리` (reading: "memory"): objects of the store, or the private memory of a CLI. Ask which one.
- `온톨로지` (reading: "ontology"): objects, links and actions as Palantir means them, not a taxonomy.
- `수업 세션` (reading: "class session"): a session that is teaching now. Never type into it and never close it.
- `라우팅` (reading: "routing"): which file a reader is sent to, or which model a task goes to.
- `컷오버` (reading: "cutover"): moving live consumers to the new thing, after checking each consumer and the way back.
- `지표` or KPI (reading: "indicator"): write it as a criterion.
