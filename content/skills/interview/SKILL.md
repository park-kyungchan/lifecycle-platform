---
name: interview
description: "Use when an intent, a design or a plan needs the user's decisions, or you have more than about five questions for him (Intent interview, Design/Plan 인터뷰, 설계와 계획을 페이지로, 기준 정하기, 라운드)."
---

# Interview

An interview turns what the user wants into decisions that a build can be judged by. He chose this way on 2026-12-23 and asked on 2026-12-24 for design and plan in the same form. The corpus describes the same thing: a page made for this one piece of work that ends with a copy button (`anthropic/writing/blog/using-claude-code-the-unreasonable-effectiveness-of-html.md`, "Custom editing interfaces"), and a team that put every design decision on one page with an example and a recommendation (`anthropic/writing/resources/articles/how-the-claude-code-team-uses-artifacts.md:96-98`). Paths that begin with `palantir/` or `anthropic/` are below `/root/workspace/external/reference-docs/`.

## Message or page

At most five questions that words can settle go into one message, each with its default; write them as `r<N>.json` all the same, so that his typed answer is settled like a pasted one (step 7). Make a page when there are more, when he has to see a thing to judge it (a look, a flow, two ways side by side), or when you expect more than one round. Never ask a long interview through a question dialog.

## Before the first round

Read what he said earlier, what the corpus says, what the store and the data show, and what one trial of 30 minutes shows. List what he did not mention. Do not ask what a source already answers; show it as a fact that he can correct.

## The rounds

- **First the questions whose answer changes the design**: who decides what, on which facts, and what then happens (`palantir/docs/foundry/use-case-life-cycle/distilling-functional-requirements.md:33`), what must never happen, what he does today, what it has to carry later.
- **Ask as many as matter, the niche ones too, and no more.** Every question has a default that you would defend and one line that says what hangs on it, so that he spends time only where he disagrees. His attention is scarcer than tokens: one long page waits for him at a time.
- **Let him answer first where it counts.** People follow the lean of an agent, experts too (86% of the time in one trial, `anthropic/writing/research/agents-judgment-calls.md:24`). At most five questions of a round, those that decide the design, carry `"first": true`: the page shows no recommendation there until he has answered, and an unanswered one stays open.
- **Propose unasked** what he did not think of, each proposal one that he can take out.
- **Show each criterion with one case that passes and one that fails**, and ask which verdict feels wrong.
- **A later round** holds only what his answer opened, what new facts changed, and answers of his that contradict each other. An item that asks an earlier one again names it, `"again_of": "r4-Q3"`; once he answered it, the earlier one is closed; left alone, it closes only what he had not decided himself. A new round takes the next free number of the intent: another wording under a number that stands is refused. Its `settled` list stands at the top of the page, so that he does not decide twice.
- **It is enough** when no open question would change the design, and two fresh models that see only the stored text give the same verdict on three cases. Then only propose to him that it ends: say why, and what one more round could still ask. He decides; meanwhile go on with what can be undone. Adjust a target after the first real trial, then lock it (`anthropic/writing/resources/articles/how-anthropics-engineers-turn-ideas-into-ai-agents.md:211`).
- **The measure of an interview** is how many criteria or design decisions changed after the build began.

## A design round and a plan round

Write the draft first (`<task directory>/DESIGN.md` or `<task directory>/PLAN.md`), take the counsel on it, and make the page from it; his answers correct the draft. The rounds of one work are numbered on, whatever their `stage`.

- **Whose question is it?** Play both ways through one real case of his. If he would do, see, wait, pay, risk and lose the same, decide it yourself and list it at the end by its effect, one line each, under `우리가 정한 것` (reading: "what we decided"). Libraries, names, schemas, tests, models and pull requests are never questions. Every question of these two stages has a `show`: what he does or sees differently.
- **Design**: one round, a second only for what he opened, about 20 items at most. Three to five real cases that he can play, among them one that fails and one that must never happen; which datum goes where and who sees it; where two ways remain, both on the same case, side by side, with the best argument for each; what it will not do.
- **Plan**: one round, on the page of the design. Each step is what he can use after it, what he must do himself, what pauses meanwhile, and the way back, with the point after which there is none. He may reorder, cut, and choose the first day of use.
- An answer that changes the intent goes back to the intent. Only work that is hard to undo or new to him gets these pages.

## The page: a fixed core, a free design

What is the same in every work is small, and the scripts hold it. What an item of a round is made of stands in one place, `ontology/contract/question.ts` of `lifecycle-platform`; its head says how to add a field, and the form, the check, the page and the store follow. Keep the files of a round in `<task directory>/interview/`: `r<N>.json` (the questions), `r<N>.html` (the page), `r<N>-answer.txt` (his words as pasted) and `r<N>-answers.md` (every decision, for the sessions that follow).

1. Write `r<N>.json`; `scripts/interview form` prints an example with every field. `scripts/interview check r<N>.json` refuses a question without a default or a reason and a criterion without both cases. It also refuses a round that does not name its `stage`, its place in the `whole`, its `basis` in the corpus, the answer file of the counsel and what it `changed`: the page shows these first, in a few plain lines.
2. Have a fresh Opus 5.6 design and build the page (skill [front-end](../front-end/SKILL.md)). It holds the line `<!-- interview -->` once, and `scripts/interview page r<N>.json design.html > r<N>.html` puts the questions and [answers.js](assets/answers.js) there. An option about a picture says in `shows` what it means, and `because` says why we recommend. The design draws what stands beside an item in a loop over `Interview.parts(id)` and keeps his choices through that one object; its first lines say how. It calls `set` for an act of his alone, because the page records whether he pressed it. Every item with options also offers `Interview.none(id, true)`, "none of these, in my words", and leads him to the field for them. Without a design file the same command prints the plain page, which is enough for a round of words. Saving in the browser, the copied text and the way back work alike then, whatever the page looks like.
3. The one counsel over the whole work also reads the questions: which is missing, which default leans, which one a source already answers. Later rounds name the same answer file, copied beside the round, as `claude` in `counsel`; `agy` is `none: counsel is Opus's`. Take a new counsel only when his answers changed the work. Then open the page in a browser: no error, `Interview.missing()` is empty (every item is on the page), one changed answer survives a reload, and the copied text goes through step 5.
4. Give him the page. In Claude Code it is an artifact of the server `claude-artifacts`, which begins private: read who can open it before every update, and put nothing private on a page that others can open. Without that server, keep the file in the task directory and name its path. Say in one or two sentences what it settles, that untouched means the default, and that he presses the copy button and pastes here.
5. `scripts/interview read r<N>.json r<N>-answer.txt > r<N>-answers.md` turns the paste into the list of all decisions. It refuses a cut answer and one to another round or wording. A paste that he wrote or cut by hand you read yourself: write it down in the form of the copied text, and go on with that file.
6. Read every item with words: a fresh Opus 5.6 proposes, you confirm, in `r<N>-readings.json`: `{"<item>": "same: <how he was understood, one sentence>"}` when the words agree with what was ticked, `"own: <how>"` when he ticked nothing or none of the options and his words are the answer (where the page offered "none of these" and he left it, rather ask again, as the page says), `"differs: <how>"`, `"drops: <how>"` when they make the question pointless, and `"adds: <request key>"` when they are an order of their own (a list holds more than one). Then `scripts/interview settle r<N>.json r<N>-answer.txt --readings r<N>-readings.json --read-by "<who read, who confirmed>" --request <key of his message>` stores the round, with the path and digest of `r<N>.html` as he was given it (`--page` names another); without the readings it prints which are missing, with `--dry-run` what it would write. Run it again after a break or a corrected paste: it writes only what differs. For a round with `people`, each of them answers on the page and is settled by a run of its own.
7. What he types instead, for one open item or for questions asked by message, goes the same way: the answer file is his message, and the readings file names each item it settles with the choice (`추천` for "as you recommend"), his words for it and the reading (`scripts/interview` without arguments shows the form). Items that it does not name stay as they are. `answer_question` refuses an item of a round. What an old round file does not say, who was asked and which item it asked again, goes into `--beside`; its file stays as it was.

**The design is free, and it is made anew for each work**, as the skill [front-end](../front-end/SKILL.md) says. It chooses the form that fits this work, for example a picture he can touch, a flow, a map, a model of the thing itself, or a comparison he can play with, and may give questions a slider, an order or a drawing instead of options.

The limits are few: he can see each question, its reason, its options and, but for the `first` ones, which one is the default without searching; plain Korean, as the skill `report` describes; and what [standalone-html.md](../report/references/standalone-html.md) asks of every page.

## His answer

- Record his message with its request id, write the answers file, and tell him in a few lines how you read what he changed, what follows from it, and where you disagree.
- In the pasted text only the choices and what stands after `덧붙임:` (reading: "added") are his. The questions and options are sentences of ours; never quote them as his words, in the store or elsewhere.
- Where his words and the option differ, nothing is decided: it stays open and is asked again. A note is often a new order: find it, give it its own request and a criterion in the intent of its program, and act on it.
- What he left alone is an assumption that holds until it is contradicted, not a decision of his; the store calls it `assumed`. What he never had on the screen (`not_seen`) makes no criterion; when the design rests on it, or he left it open, it is asked again.
- `interview settle` put the criteria he agreed to or left alone into the store. Draw one from other answers with `scripts/interview criterion <question>... --statement ... --check ... [--use <store>:<action type>]`, and name the answers of an existing one with `--add-to <criterion>`; waive those that `settle` names after a correction. The next step of the intent names the next round. `scripts/interview thread <question>` shows later what became of an answer.
- A pasted answer settles the questions on the page and nothing else. The confirmation of the intent and the acceptance of an act that cannot be undone are asked for in the pane and come as a message that the user types.
