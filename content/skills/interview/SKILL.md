---
name: interview
description: "Use when an intent, its criteria or a design needs the user's decisions over several rounds (Intent interview, 인터뷰 진행, 기준 정하기, 라운드), or when you have more than about five questions for him: the rounds, the page he answers on, its free design, and how his answer comes back into the task."
---

# Interview

An interview turns what the user wants into decisions that a build can be judged by. Here thought pays most: with a specification from an in-depth interview, models of different strength built alike (`anthropic/writing/blog/spending-your-effort.md:82-86`, one author's trial). The user chose the way below on 2026-12-23, after a page with 70 questions and 64 criteria on which he changed twelve answers and pasted them back. The corpus describes the same thing: a page made for this one piece of work that ends with a copy button (`anthropic/writing/blog/using-claude-code-the-unreasonable-effectiveness-of-html.md`, "Custom editing interfaces"). Paths that begin with `palantir/` or `anthropic/` are below `/root/workspace/external/reference-docs/`.

## Message or page

At most five questions that words can settle go into one message, each with its default. Make a page when there are more, when he has to see a thing to judge it (a look, a flow, two ways side by side), or when you expect more than one round. Never ask a long interview through a question dialog.

## Before the first round

Read what he said earlier, what the corpus says, what the store and the data show, and what one trial of 30 minutes shows. List what he did not mention. Do not ask what a source already answers; show it as a fact that he can correct.

## The rounds

- **First the questions whose answer changes the design**: who decides what, on which facts, and what then happens (`palantir/docs/foundry/use-case-life-cycle/distilling-functional-requirements.md:33`), what must never happen, what he does today, what it has to carry later.
- **Ask as many as matter, the niche ones too, and no more.** Every question has a default that you would defend and one line that says what hangs on it, so that he spends time only where he disagrees. His attention is scarcer than tokens: one long page waits for him at a time.
- **Let him answer first where it counts.** People follow the lean of an agent, experts too (86% of the time in one trial, `anthropic/writing/research/agents-judgment-calls.md:24`). At most five questions of a round, those that decide the design, carry `"first": true`: the page shows no recommendation there until he has answered, and an unanswered one stays open.
- **Propose unasked** what he did not think of, each proposal one that he can take out.
- **Show each criterion with one case that passes and one that fails**, and ask which verdict feels wrong.
- **A later round** holds only what his answer opened, what new facts changed, and answers of his that contradict each other. Its `settled` list stands at the top of the page, so that he does not decide twice.
- **It ends** when no open question would change the design, and two fresh models that see only the stored text give the same verdict on three cases. Settle what the product does before the design begins. Adjust a target after the first real trial, then lock it (`anthropic/writing/resources/articles/how-anthropics-engineers-turn-ideas-into-ai-agents.md:211`).
- **Good criterion:** "The encrypted backup restores on another machine with an empty database, and the store answers there": one claim, each step named by its check. **Bad:** "Agents decide from the Ontology more often and it saves work": two claims, and the share can rise without a saving.
- **The measure of an interview** is how many criteria or design decisions changed after the build began.

## The page: a fixed core, a free design

What is the same in every work is small, and the scripts hold it. Keep the files of a round in `<task directory>/interview/`: `r<N>.json` (the questions), `r<N>.html` (the page), `r<N>-answer.txt` (his words as pasted) and `r<N>-answers.md` (every decision, for the sessions that follow).

1. Write `r<N>.json`; `scripts/interview form` prints an example with every field. `scripts/interview check r<N>.json` refuses a question without a default or a reason and a criterion without both cases.
2. Have the page designed. It holds the line `<!-- interview -->` once, and `scripts/interview page r<N>.json design.html > r<N>.html` puts the questions and [answers.js](assets/answers.js) there. The design draws the questions from `Interview.round` and keeps his choices through that one object; its first lines say how. Saving in the browser, the copied text and the way back work alike then, whatever the page looks like.
3. Before he sees it, let two fresh runs that do not know your view read his words, the sources and the questions (skills `agy-print` and `claude-print`): which question is missing, which default leans, which one a source already answers. Then open the page in a browser: no error, `Interview.missing()` is empty (every item is on the page), one changed answer survives a reload, and the copied text goes through step 5.
4. Give him the page. In Claude Code it is an artifact of the server `claude-artifacts`, which begins private: read who can open it before every update, and put nothing private on a page that others can open. Without that server, keep the file in the task directory and name its path. Say in one or two sentences what it settles, that untouched means the default, and that he presses the copy button and pastes here.
5. `scripts/interview read r<N>.json r<N>-answer.txt > r<N>-answers.md` turns the paste into the list of all decisions. It refuses a cut answer and one to another round or wording. A paste that he wrote or cut by hand you read yourself.

**The design is free, and it is made anew for each work.** Whoever designs it chooses the form that fits this intent, for example a picture he can touch, a flow, a map, a chart, a model of the thing itself, or a comparison he can play with, and may give questions a slider, an order or a drawing instead of options. Give the design to a strong model (Opus 5.6, or its like in the policy file; skill `claude-print`), with the questions, the facts and the user's words, without a layout of yours and without an earlier page as a pattern. Praise words alone lead every page to the same look (`anthropic/writing/engineering/harness-design-long-running-apps.md:55`), so ask it for three ideas drawn from the subject itself, one of them chosen with a reason, and for the habits it leaves out, the look of the last page among them. Put this sentence of the user into its order, word for word:

> 절대 고정관념에 얽매이지 말고 opus-5.6과 같은 모델이 창의적이고 획기적이고 도전적인 디자인으로 만들라고 해야돼 (reading: tell it that it must never be bound by fixed ideas, and that a model like Opus 5.6 is to make a design that is creative, groundbreaking and daring.)

The limits are few: he can see each question, its reason, its options and, but for the `first` ones, which one is the default without searching; plain Korean, as the skill `report` describes; and what [standalone-html.md](../report/references/standalone-html.md) asks of every page. An effect that makes answering slower is a fault of the design.

## His answer

- Record his message with its request id, write the answers file, and tell him in a few lines how you read what he changed, what follows from it, and where you disagree.
- In the pasted text only the choices and what stands after `덧붙임:` (reading: "added") are his. The questions and options are sentences of ours; never quote them as his words, in the store or elsewhere.
- What he wrote beside a question weighs more than the option he picked. A note is often a new order: find it, give it its own request or intent, and act on it.
- What he left alone is an assumption that holds until it is contradicted, not a decision of his (`ap intent`, `op` `assume`). What he never had on the screen or left open and the design rests on is asked again.
- The settled criteria go into the store (`ap intent`), and the next step of the intent names the next round.
- A pasted answer settles the questions on the page and nothing else. The confirmation of the intent and the acceptance of an act that cannot be undone are asked for in the pane and come as a message that the user types.
