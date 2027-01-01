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
- R6 [draft]: What the store could not hold is refused before he sees it: `interview check` names each field that is longer than its bound (`too_long`), and measures the rows as `interview settle` writes them, where several fields share one property.
- R7 [draft]: Every field with a label reaches the page through `Interview.parts(id)`, in the order of the definition, and `Interview.missing()` names each item that the page does not draw.
  Of a question that he answers before he sees the default, the recommendation and what we say for and against it are left out until he has chosen an option; who answers it in his own words is not shown them.
- R8 [draft]: An answer belongs to one wording. The page drops an answer that the browser kept for another wording of the item, and `interview read` and `interview settle` refuse a copied text whose digest is not that of the round file (`answer_to_another_wording`).
- R9 [draft]: The press is kept apart from the default.
  The copied text says for each item that he wrote beside without pressing that it was not pressed; the stored `pressed` is `yes`, `no`, `not_seen` (R29), `typed` where he pressed nothing and a reader took the answer from his words, or `not_known` where an older page printed the default as his tick.
  The store refuses an answer that is `typed` and does not say how his words were read (`typed_without_a_reading`).
- R10 [draft]: A copied text that was cut, that belongs to another round, or that names among its answers an item the round does not have is refused, and nothing of it is taken.
- R11 [draft]: No word of his is lost.
  A line behind the answers that is none of ours goes to his words on the whole round; one that only the script of the page he answered writes is no word of his and is named instead.
  `interview settle` prints the words around the copied text, and his own line breaks are kept.
- R12 [draft]: `interview settle` stores each item of the round as one `question` under the key `<intent>-r<N>-<item>`, with what he saw, the options, what we recommended, the choice, the press, his words, the round, who was asked and the request that holds his message;
  his words on the whole are the item `all`.
  Choices out of several options stay a list.
  `answer` is made by the program from the choice, or from his words where he took none of the options (R35), and is never given.
- R13 [draft]: The state of an item says who decided.
  `answered`: he pressed it, or his words agree with the default, chose an option or are the answer themselves.
  `assumed`: he left it alone, or wrote only an order of its own beside it, so our default holds.
  `open`: he left open what he had to answer first, or tick and words differ.
  `withdrawn`: his words made it pointless (R30).
- R14 [draft]: Words are read by somebody, never guessed at.
  `interview settle` refuses the whole round, and writes nothing, while an item with words or a free answer, or his words on the whole, has no reading: one of `same: <how>`, `own: <how>` (R35), `picks: <what>` (R32), `differs: <how>` and `drops: <how>`, and `adds: <request key>` beside it or alone.
  It prints each one that is missing with his words beside it.
- R15 [draft]: An order in a note has a request of its own. The reading `adds` names requests that are in the store and are not the one of the copied text itself; the item keeps them in `adds`.
- R16 [draft]: Settling again writes only what differs.
  The same text a second time, also from a later message or read by another, writes nothing; a run that broke goes on where it stopped; a label renamed since rewrites no row whose page is the same.
  A round that is larger than one request of the engine goes in several.
- R17 [draft]: A corrected text changes the corrected items alone. `interview settle` names each criterion that rests on an answer replaced in this way, for the Lead to waive by the user's word, and refuses a text that is older than the one an item stands on (`older_paste`).
- R18 [draft]: An item that asks an earlier one again (`again_of`) closes it as soon as he answered it, or saw it and left it alone when the earlier one was not decided by him: the earlier one becomes `replaced` in the same step, the later row is the state of the matter, and no later settling opens the earlier one again.
  Our default replaces no decision of his: where he left the later item alone and had answered the earlier one or made it pointless, the earlier one stands, `interview settle` prints both, and no criterion rests on the later one (`his_decision_stands`).
  An answer that had replaced such a decision and that he takes back leaves the later item `open`.
  An earlier item that is not in the store is refused (`again_unknown`).
- R19 [draft]: An item that two people decide is one `question` for each, its key ending in the person.
  Where they chose unlike, the row that came later is `open` and `differs` names both choices; a correction that brings them together decides both rows.
  The page asks who answers, and an answer to an item that this person is not asked is refused.
- R20 [draft]: `interview settle` names every field of the round file that it did not carry: those of an item that the definition does not know, and those of the round itself, which stay in the file alone.
- R21 [draft]: With `--dry-run` `interview settle` prints what it would write and writes nothing.
- R22 [draft]: `interview settle` makes a `criterion` of the intent from each criterion item that he agreed to, or saw and left alone, once, with a `check` made of its two cases and with the question it rests on.
  It says which ones he left alone.
  A text from a page that did not keep the press makes none.
- R23 [draft]: `interview criterion` draws a criterion from one or more other decided questions of an intent, once for the same words; a question that is open, or that he never had on his screen, is refused.
- R24 [draft]: `interview thread` prints what became of an answer and stores nothing: the question, its state, the choice, his words and how they were read, when he answered, or that he gave no reason, what is expected of it, until when, and what came, or that nothing is expected, each criterion that rests on it with its check, its state, the evidence and the time of the check, or that no criterion rests on it, and for the act named as its use how often, first and last it was applied since the criterion was added, read from the log of that store.
  Which change served the criterion is not recorded, and the output says so.
  Where he typed a short word that only chooses, it reads his message from the request that the row names and prints it as his: whole up to 300 bytes, else the first 300 with the key of the request, and it says that the part which answers this item was not kept.
- R25 [draft]: The store holds the same rules against every caller.
  `settle_question` and `settle_question_again` belong to the role `lead` and refuse an item that is not settled by a current request of the user with verified words, one that is decided although `differs` is filled, one that is `answered` without his press or his words, one that is `withdrawn` without his words and their reading, one that was asked outside a round, and one that is replaced.
  `answered_at` of an item is `said_at` of the request by which its state stands, never the time of writing; an open item has it too, because the engine clears no value.
  `answer_question` refuses an item of a round (`item_of_a_round`), for which `sql_decisions_due` names `settle_question`, and `withdraw_question` refuses every question to the user.
- R26 [draft]: `interview page` puts the questions at the one marker of a design, where no text of a question can end the script element; without a design it prints the plain page, and refuses a question whose answer that page has no control for (`design_needed`).
- R27 [draft]: What he types is settled like what he pastes.
  For a message of his, `interview settle` takes from the readings file, for each item that it names, the choice (`추천` takes the recommendation as it stands in the file), his words for it and their reading, and touches no other item;
  so an open item, a round asked by message and an answer typed beside a page have one way into the store.
  Words that do not stand in the stored words of the request are refused (`words_not_his`).
- R28 [draft]: A row says among what he chose.
  It keeps what follows from each option (`shows`) and why we recommended (`because`), and in `given` the path and the SHA-256 digest of the page and of the round file as he was given them, with the digest of the wording.
  A page that is missing, or that does not hold the wording of the round file, is refused (`page_missing`, `page_of_another_wording`); a round asked by message has the message, where one is known, and the file (R39).
- R29 [draft]: What he never had on his screen is no answer of his. The item is stored with `pressed` `not_seen` and the state that our default gives it, `interview settle` names it, `interview thread` says so, and no criterion can rest on it.
- R30 [draft]: Words of his can make a question pointless. The reading `drops: <how>` stores the item as `withdrawn` by his request, so that it is asked no more; without words of his it is refused (`dropped_without_his_words`), and a later reading can put it right.
- R31 [draft]: A criterion names every question it rests on.
  `interview criterion <question>... --add-to <criterion>` adds more to an existing one and changes nothing else of it.
  The store refuses a list that leaves out one it holds, or adds one that is open, that he never saw, or that belongs to another intent (`question_not_decided`).
- R32 [draft]: How his words were understood is kept beside them in one sentence (`reading`), with who read and who confirmed it (`read_by`); a reading without a reader is refused (`reader_missing`).
  `reason` holds words of his alone. A typed word that only chooses ("a", "as recommended") is read as `picks: <what it points to, by its name>`: the choice is kept and `reason` stays empty; beside a tick that reading is refused, for there his note would be lost.
- R33 [draft]: What we recommended is kept in `default_answer` in the form of `answer`, for every kind of item, so that where he departs from us is one comparison of two properties.
- R34 [draft]: One number, one round.
  `interview settle` refuses a round when items with another wording stand under its number in the intent, and writes nothing (`round_of_another_wording`); the same wording is the same round, wherever its file lies and whatever changed in the fields of the round itself.
  The store refuses another text for an item that stands (`another_question`).
- R35 [draft]: He may take none of the options. The page offers it, and the reading `own: <how>` says it for words that he wrote or typed without a tick: the item is `answered`, `choice` is empty and `answer` holds his own words.
  Beside a tick of his, or one of an old page that may be his, `own` is refused (`reading_impossible`): there words that differ decide nothing.
  None of the options and no words is no answer: the item stays open.
- R36 [draft]: What an old round file does not say is given beside it, for the file cannot change without losing its page: `--beside` names for an item who was asked and which earlier item it asked again.
  Several people on a page that does not say who answered stand in one row.
  Said once, it stays; what the round file says itself cannot be said otherwise (`beside_known`).
- R37 [draft]: A question says who proposes, the way until now and what speaks against the recommendation, and all three are shown to him and kept in `seen`.
  `interview check` and `interview page` write who proposes into each item that does not say it, from the record of the session that asks: its last model and its id; a key of `people` names a person instead. Said once, it stays.
  `interview check` refuses a round without a session's record (`proposer_unknown`), a question that names neither an option as today's way nor `none` (`now_missing`, `now_malformed`), and one that leaves out what speaks against its recommendation (`against_missing`).
  Rounds from before stay readable.
  `against` is never empty: `interview check` and `interview message` refuse an empty one and a bare "nothing", "none" or "없음" (`against_missing`).
  It says what speaks against the recommendation, or `none found in <where one looked>`, and he reads that nobody found anything and where it was looked for; in a round asked by message it may be null.
  `question.from` holds who proposed, of a person the key in `people` alone, because that property is not restricted; it is `interview` only where nobody is named.
  Where one person alone is asked, `said_by` holds that one, for the words of the request are verified as his; on a page from before the press was kept, and where `--beside` names who was asked, it stays `not known`.
  Of a `first` question that he left open or answered in his own words, `seen` names the recommendation, our reason and the counter-argument as not shown.
- R40 [draft]: A round asked by message is written by the program.
  `interview message r<N>.json` checks what `interview check` checks, but lets `because`, `against` and `now` be null, which says that it is not shown to him.
  It writes who proposes as R37 says, or whom `--by` names: a key of `people`, or a session, of which it reads the model. An item for which a program wrote another session is refused then (`proposer_known`).
  It writes `r<N>.message.md` and prints the same text: every text that the rows will say he saw, word for word, and nothing of what is null. A `first` question is refused (`first_needs_a_page`), for a message cannot show a thing after his answer.
  `seen` names what is null apart, as not shown, and `interview thread` prints that on a line of its own.
  On a page all is shown: `interview check`, `interview page`, and `interview settle` of a round that has a page refuse null (`not_shown_on_a_page`).
  `interview settle` names every field that `interview check` asks for and the round file leaves out, and who proposed where nobody is named; it refuses nothing for it, so that old rounds stay readable.
- R39 [draft]: Whether he was shown just these words is told by the program, never by the one who wrote the round.
  `given` ends with `shown: copied` or `shown: retold by the one who wrote the round`, and `interview settle` and `interview thread` print it.
  Copied is a page that holds every text which the rows say he saw, and a message that holds them and that stands in the record of the session that proposed the round, or of the one that settles it, before his answer.
  Word for word, but for who proposes; white space and the marks of Markdown do not count.
  A file alone, `r<N>.message.md` or the one that `--shown` names, is kept in `given` with its digest and proves nothing: the rows say retold, and `settle` says that it was not found in the session, or which items and fields the file lacks.
  The round file itself is refused as `--shown` (`shown_is_the_round`).
  What is null is left out of this, and listed as not shown all the same. Another CLI keeps no such record, and its rounds by message say retold.
- R38 [draft]: What is expected of an answer is made from its parts, and belongs to that answer.
  `interview expect <question>` keeps a `decision` that names the question, with `expected` and `due_at` made from what is counted, its value until now, the first and the last day, the least number of cases looked at, and which result would show it right;
  a missing part, an end before the start and a least number below 1 are refused.
  The sentence leaves three outcomes and no fourth: not known below the least number of cases, else right, and otherwise wrong.
  An item that is open, that he never saw, or that is our default beside a decision of his is refused, by the store too but for the last (`question_not_decided`).
  No word of the round is copied into it, because the texts of a decision are not restricted.
  When an answer changes, opens again or is replaced, `interview settle` names each expectation of it that is not judged yet, and `interview thread` says beside it that it was made for an earlier answer. The store refuses nothing for it.
  `owner_choice` is the kind of a decision that names a question; the store refuses it without one (`owner_choice_without_question`).
  `interview settle` ends by naming the answers of the round of which nothing is expected yet.

## Interface

`content/skills/interview/scripts/interview` with the verbs `form`, `check`, `page`, `message`, `read`, `settle`, `criterion`, `expect` and `thread`; its first lines give the arguments.
A refusal prints lines `<code>@<place>: <detail>` on standard error and exits 1.

## Not included

- Which change serves a criterion: that comes with the review side, in a version of the schema of its own.
- Judging an answer: a reading is given by a person or a model and confirmed by the Lead; the script only asks for it.
- The questions when the page is given: an item is stored when its answer comes back.
