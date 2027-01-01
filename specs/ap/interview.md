# The interview: one definition of an item, and its way into the store

Purpose: what the user is asked in an interview round, what he saw, chose and wrote, and what followed from it stand in the work store as he gave them, and a field of an item is declared in one place.
Each rule is one behaviour. The words of the skill are in `content/skills/interview/SKILL.md`.

## Requirements

- R1 [draft]: One row, one build.
  A field of an item of a round is declared by one row of `FIELDS` in `ontology/contract/question.ts`, and `bun ontology/contract/build.ts` writes from it the property, the parameter and the `set` of both settle actions in `ontology/work.schema.json`, the table `content/skills/interview/assets/fields.json`, and the section of a later version in `ontology/README.md`.
  The row taken out and built again gives the files as they were, as long as its version is not merged.
- R2 [draft]: No file changes alone. `ontology/contract/built.json` holds the digests of the definition, of the builder and of each part they write; a test names every one that is not what its digest says, and it needs no `bun` for that.
- R3 [draft]: The head of `ontology/contract/question.ts` is the whole guide for the next builder: at most 40 lines, and it names every file that the build writes.
- R4 [draft]: Every property of `question` that can hold text of a round or a person is restricted. The build refuses a row that says neither `restricted: true` nor the reason why it can hold none (`restricted_unsaid`).
- R5 [draft]: `interview check` refuses a round that he could not answer by leaving it alone or that does not show how it came about, with exit 1 and one line `<code>@<place>` for each fault: among them an item without its default, its reason or both cases of a criterion, one id twice, more than five questions that ask before the default is shown, and a round without its stage, its place in the whole, its basis or an answered counsel.
  `interview page` refuses the same; `interview read` asks only for the form of the items, so that older rounds stay readable.
- R6 [draft]: What the store could not hold is refused before he sees it: `interview check` names each field that is longer than its bound (`too_long`).
- R7 [draft]: Every field with a label reaches the page through `Interview.parts(id)`, in the order of the definition, and `Interview.missing()` names each item that the page does not draw.
  Of a question that he answers before he sees the default, the recommendation and its reason are left out until he has answered.
- R8 [draft]: An answer belongs to one wording. The page drops an answer that the browser kept for another wording of the item, and `interview read` and `interview settle` refuse a copied text whose digest is not that of the round file (`answer_to_another_wording`).
- R9 [draft]: The press is kept apart from the default. The copied text says for each item that he wrote beside without pressing that it was not pressed; the stored `pressed` is `yes`, `no`, `not_seen` (R29), or `not_known` where an older page printed the default as his tick.
- R10 [draft]: A copied text that was cut, that belongs to another round, or that names among its answers an item the round does not have is refused, and nothing of it is taken.
- R11 [draft]: No word of his is lost. A line behind the answers that is none of ours goes to his words on the whole round, `interview settle` prints the words around the copied text, and his own line breaks are kept.
- R12 [draft]: `interview settle` stores each item of the round as one `question` under the key `<intent>-r<N>-<item>`, with what he saw, the options, what we recommended, the choice, the press, his words, the round, who was asked and the request that holds his message;
  his words on the whole are the item `all`.
  Choices out of several options stay a list.
  `answer` is made from the choice by the program and is never given.
- R13 [draft]: The state of an item says who decided.
  `answered`: he pressed it, or his words agree with the default or chose it.
  `assumed`: he left it alone, or wrote only an order of its own beside it, so our default holds.
  `open`: he left open what he had to answer first, or tick and words differ.
  `withdrawn`: his words made it pointless (R30).
- R14 [draft]: Words are read by somebody, never guessed at.
  `interview settle` refuses the whole round, and writes nothing, while an item with words or a free answer, or his words on the whole, has no reading: one of `same: <how>`, `differs: <how>` and `drops: <how>`, and `adds: <request key>` beside it or alone.
  It prints each one that is missing with his words beside it.
- R15 [draft]: An order in a note has a request of its own. The reading `adds` names requests that are in the store and are not the one of the copied text itself; the item keeps them in `adds`.
- R16 [draft]: Settling again writes only what differs.
  The same text a second time, also from a later message or read by another, writes nothing; a run that broke goes on where it stopped; a label renamed since rewrites no row whose page is the same.
  A round that is larger than one request of the engine goes in several.
- R17 [draft]: A corrected text changes the corrected items alone. `interview settle` names each criterion that rests on an answer replaced in this way, for the Lead to waive by the user's word, and refuses a text that is older than the one an item stands on (`older_paste`).
- R18 [draft]: An item that asks an earlier one again (`again_of`) closes it as soon as it is not open and he had it on his screen, answered or left alone: the earlier one becomes `replaced` in the same step, the later row is the state of the matter, and no later settling opens the earlier one again.
  An earlier item that is not in the store is refused (`again_unknown`).
- R19 [draft]: An item that two people decide is one `question` for each, its key ending in the person.
  Where they chose unlike, the row that came later is `open` and `differs` names both choices; a correction that brings them together decides both rows.
  The page asks who answers, and an answer to an item that this person is not asked is refused.
- R20 [draft]: `interview settle` names every field of the round file that the definition does not know and that it therefore did not carry.
- R21 [draft]: With `--dry-run` `interview settle` prints what it would write and writes nothing.
- R22 [draft]: `interview settle` makes a `criterion` of the intent from each criterion item that he agreed to, or saw and left alone, once, with a `check` made of its two cases and with the question it rests on.
  It says which ones he left alone.
  A text from a page that did not keep the press makes none.
- R23 [draft]: `interview criterion` draws a criterion from one or more other decided questions of an intent, once for the same words; a question that is open, or that he never had on his screen, is refused.
- R24 [draft]: `interview thread` prints what became of an answer and stores nothing: the question, its state, the choice, his words and how they were read, each criterion that rests on it with its check, and for the act named as its use how often, first and last it was applied since the criterion was added, read from the log of that store.
  Which change served the criterion is not recorded, and the output says so.
- R25 [draft]: The store holds the same rules against every caller.
  `settle_question` and `settle_question_again` belong to the role `lead` and refuse an item that is not settled by a current request of the user with verified words, one that is decided although `differs` is filled, one that is `answered` without his press or his words, one that is `withdrawn` without his words and their reading, one that was asked outside a round, and one that is replaced.
  `answer_question` refuses an item of a round (`item_of_a_round`), and `withdraw_question` refuses every question to the user.
- R26 [draft]: `interview page` puts the questions at the one marker of a design, where no text of a question can end the script element; without a design it prints the plain page, and refuses a question whose answer that page has no control for (`design_needed`).
- R27 [draft]: What he types is settled like what he pastes.
  For a message of his, `interview settle` takes from the readings file, for each item that it names, the choice, his words for it and their reading, and touches no other item; so an open item, a round asked by message and an answer typed beside a page have one way into the store.
  Words that do not stand in the stored words of the request are refused (`words_not_his`).
- R28 [draft]: A row says among what he chose.
  It keeps what follows from each option (`shows`) and why we recommended (`because`), and in `given` the path and the SHA-256 digest of the page and of the round file as he was given them.
  A page that is missing, or that does not hold the wording of the round file, is refused (`page_missing`, `page_of_another_wording`); a round asked by message has the file alone.
- R29 [draft]: What he never had on his screen is no answer of his. The item is stored with `pressed` `not_seen` and the state that our default gives it, `interview settle` names it, `interview thread` says so, and no criterion can rest on it.
- R30 [draft]: Words of his can make a question pointless. The reading `drops: <how>` stores the item as `withdrawn` by his request, so that it is asked no more; without words of his it is refused (`dropped_without_his_words`), and a later reading can put it right.
- R31 [draft]: A criterion names every question it rests on.
  `interview criterion <question>... --add-to <criterion>` adds more to an existing one and changes nothing else of it.
  The store refuses a list that leaves out one it holds, or adds one that is open, that he never saw, or that belongs to another intent (`question_not_decided`).
- R32 [draft]: How his words were understood is kept beside them in one sentence (`reading`), with who read and who confirmed it (`read_by`); a reading without a reader is refused (`reader_missing`).
- R33 [draft]: What we recommended is kept in `default_answer` in the form of `answer`, for every kind of item, so that where he departs from us is one comparison of two properties.

## Interface

`content/skills/interview/scripts/interview` with the verbs `form`, `check`, `page`, `read`, `settle`, `criterion` and `thread`; its first lines give the arguments.
A refusal prints lines `<code>@<place>: <detail>` on standard error and exits 1.

## Not included

- Which change serves a criterion: that comes with the review side, in a version of the schema of its own.
- Judging an answer: a reading is given by a person or a model and confirmed by the Lead; the script only asks for it.
- The questions when the page is given: an item is stored when its answer comes back.
