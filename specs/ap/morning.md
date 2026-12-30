# Morning mail: one message a day that makes "what is left?" unnecessary

Purpose: `scripts/ap-morning`, started once a day at 22:00 UTC (07:00 in Korea) by a timer, mails the owner in plain Korean what he has to do, what he can use now, what went wrong, what is left, and what he ordered to hear always, whether or not any agent runs.

## Requirements

- R1: Once a day, and never in silence.
  `--send` sends at most one mail for each day of Korea, holds a lock on the state directory from the look at the state to the end, and keeps that day in `<state-dir>/state.json` (mode `0600`);
  a second `--send` of the same day sends nothing and exits `0` with `already_sent`.
  A mail that surely did not leave exits `1`, and the next `--send` tries again: every fault before the call `send_email`, and in that call only a refused connection, a name not found, or a status `4xx`, of the server or in the tool's answer.
  Any other fault in that call, an error that the tool or the protocol answers included, leaves unknown whether the mail left: it exits `3`, and each further `--send` of that day exits `3` with `unclear_read_the_mailbox` and sends nothing.
  A mail that left although a source could not be read exits `2`, so that `ap watch` sees the unit fail.
- R2: The reading.
  Without `--text` or `--send` the program prints the reading, one JSON object, and each part of it that is `null` was not read:
  `day`, `hours` (since the last mail whose roster, `new`, `landed`, `trouble` and `left` were all read, else 24, at most seven days; so what a silent morning missed comes in the next mail), `errors` (part and class of the error);
  `ask` (`waiting`, and of one question `key`, `say`, `reply`);
  `new` and `trouble.told` (sentences of the rows of R3);
  `landed` (for each area the merges that landed, first those with an installation on record, then those without);
  `trouble` (`new`: findings of severity `act` or `urgent`, not dismissed, that were first seen or reopened in the time, each once, `fixed`: those of them that are closed, `kinds`: the others by detector, `open`: every such finding in state `open` or `planned`, `login`: `live` when one of `watch:login` is in those states, whenever it began, else `ended` when one was first seen or ended in the time, else `null`);
  the row of a finding keeps no trace that it was reopened, so the reopenings come from the store's log, also of one that closed again;
  a finding whose newest reopening and newest close are of one pass of `ap watch` (one `actor.session`) was dismissed until it ended (`specs/ap/watch.md` R5) and counts as dismissed, in `new` and in `fixed`;
  nothing of this is kept in `state.json`, so the first mail and one after a lost state read the last 24 hours in the same way;
  a finding whose severity only rose is not new;
  `watched` (`true` when `ap watch` ended a whole pass in the last hour);
  `copies` (each unit of the nightly and hourly copies under `ok`, `bad` or `unknown` by the last end of its job in the journal, never `ok` without one);
  `left` (`total`: the intents in state `draft`, `assumed` or `confirmed`, by `areas`, the one whose first word of the owner is `oldest`, and how many were `done` (met) or `dropped` (retired) in the time);
  `usage` (per cent of the week's Claude limit used in the last 24 hours and in the 24 hours `before`, `null` also when the feed does not cover them, as on the morning after the week begins anew);
  `cost` (won paid `beyond` the Google Cloud credit, credit `left`, `until`;
  and, from the last line of the cost watch's log, which has taken off what is spent and not billed yet, the won `to_90` until 90 per cent of the credit is used, and what is `spare` of the whole credit after what runs every day until it ends, neither on its last day), from a bill read in the last 26 hours;
  `always` (each open question to the user of class `reminder`).
  The program calls only `ont search`, `ont around` and `ont log`, never a write, and never `sql_decisions_due`, which stops at 80 rows.
- R3: The owner's sentences are rows.
  An agent that brings something into use for the owner or his sister opens a finding of kind `note`, severity `info`, detector `owner:new`, whose summary is one Korean sentence that he reads as it stands;
  detector `owner:told` is the same for a mistake that he must hear of; a dismissed one is not said.
  A question to the user carries its Korean sentence as `text` and the line that he types as `command`;
  a reminder that he ordered is a question of class `reminder`, and it returns each morning until it is answered or withdrawn.
  Such a sentence is said only when it has at most 90 characters, at least half of them Korean, and holds no name or number of the pupils' rosters, no address, link, long token, telephone number or sum of money, nor what looks like one (seven digits however parted, a number before `원`);
  any other, and each one while the rosters cannot be read, is counted in the mail and not said.
- R4: The one thing to do.
  At most one thing is asked, with one short line to type to any agent, never a link or a button.
  Questions whose key begins with `q-cap-` never appear.
  On the first three mornings the mail asks for the word `메일 봤어` until a request in the store, said since midnight in Korea of the first of them, begins with `메일 봤`;
  then the question that is due within a day, else one of the waiting questions in turn, a day each.
- R5: The words.
  `scripts/ap_morning_words.py` holds every word of the mail, the plain names of works, and the Korean of rows that stand in English.
  The text has at most 600 characters: the least needed lines go first, and the mail says how many went.
  The thing to do, a failed copy, a missing record of a copy, a login path that is changed or not read, or was so in the time, the count of new problems, the count of what is left and each part that could not be read are never left out, but for `usage`, whose line is then missing.
  Subject and text take what is new from one function: a failed copy or a told mistake makes the subject say `있음` (there is), and neither an unread or missing copy nor an `ap watch` that stands still lets it say `0`.
  A problem is named by the place where its detector looks, never by what happened there, and one of no known detector is called unknown.
  Nothing is called used, installed or copied without the row that shows it.
- R6: Nothing private leaves.
  Output, log, state and exit messages hold no sentence of a row, no address and no token;
  only `--text` and the reading print the mail, for the agent that asks.

## Interface

`scripts/ap-morning [--text | --send] [--reading <file>] [--config <path>] [--mcp-url <url>] [--state-dir <dir>] [--usage <file>] [--cost <file>] [--watch <file>] [--roster <file>]`.
`--reading` renders a stored reading and is refused with `--send`.
The mail goes the way of `specs/ap/login-alarm.md` R3, with its code and its config.

## Not included

- An approval, a merge, an answer to a question, a mail to anybody else.
- The timer and its service, and the alarm when no mail left (`deploy/`, `specs/ap/watch.md`).
