# Judging designs, changes and findings

Read this when you write or judge a design, have a change reviewed, or decide what to do with a finding.

## A design

A design answers these questions, briefly and from facts read today: What is true now, and where is that shown? Who uses the result first, and in which run? What exists already and is reused? What was decided, and which options were rejected, "do not build it" among them? What must stay true, and which check shows it? In which order does it land, how is each step undone, and from which point on can it no longer be undone? What does the user still have to decide? What are you least sure of? Cite a claim about published practice as `path:line`, and say what you could not read.

Two rules catch most bad designs. A fact has one authority and a mechanism has one implementation. An effect on the outside world has one safe form: record the attempt, refuse a second one while the first is open, perform it once, read the target, close the record.

A change to the store's schema also follows the skill `ontology-engineering`. `ap intent check-design <absolute path>` checks the form of the section `## Ontology`, and only the form.

For the attack, give another model family the design, the user's words and the sources, and ask for counterexamples, wrong facts and questions the design leaves open. Do not tell it which verdict you expect. `ap-adhoc-run --runtime auto --task review --author-family <family> --target-artifact <design>` starts it (`ap-adhoc-run --help` names the other options) and refuses a third review of one design with `design_review_limit`. When the revised design is still wrong in substance, the answer is another design or a question to the user, not another round.

## A change

One reviewer of another family reads the finished diff against its goal and the repository's `REVIEW.md`. These always block: loss or exposure of data, an effect that cannot be undone and has no guard, a new way to gain an effect, a credential or a way around a limit, and a check that was weakened. Anything else blocks only when a command or a test shows it and a real caller reaches it. A claim without proof is a note.

A repair makes a new head, and the new head is reviewed again. Give the repairs to the cause and not to the words of the finding. When a second repair still leaves something that blocks, change the design of that part.

Before you approve a head that waits for the Lead, read its production diff yourself. Green checks and an accepted review do not show that the parts work together: do one real use before you call the work done.

## Findings and failures

Every finding gets one answer: fix it now, plan it, keep it with a reason, or dismiss it with a reason (`plan_finding_as_intent`, `close_finding`, `dismiss_finding`). `open_finding` records a new one with `path:line` and one cause.

A refusal is answered by changing what it refused, never by weakening the rule. When the user corrects you, or the same mistake comes back, change what allowed it: a check, a refusal or a setting at the act. Write a sentence only when the matter needs judgement.
