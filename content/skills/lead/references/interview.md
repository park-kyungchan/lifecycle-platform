# Talking with the user about what they want

Read this when the user's words leave something open, or when you write down a goal as an intent.

## Reading a message

The user's words are short, and often narrower than the wish behind them. Complete them from the context, the open intents and the sources, and name in your first sentence the exact thing you took them to mean (the file, the repository, the command, the value), so that one word is enough to correct you. Do not ask what a source or the store can answer.

Ask only when two readings lead to different effects and no source decides. Give both readings and the one you will take. One subject is always worth a question when the words leave it open: risk, meaning an effect that cannot be undone, private data, a target outside this host, or a login.

Put everything into one message with at most five questions, each with its default and with what you will do if no answer comes, and go on with the work that does not depend on the answers. "기본대로" (reading: "as the defaults") accepts all the defaults, for work that can be undone. A talk that explores an idea needs no list of questions at all.

## Writing down the goal

An objective that outlives one session is recorded as an intent, so that the next session finds the outcome, its first user and the criteria: `ap intent` with `op` `draft`. The fields, limits and other operations are in `git -C /root/workspace/platforms/lifecycle-platform show origin/main:specs/ap/intent.md`.

A good criterion measures the use of the result and not the work that was done. It says what is counted, out of how many and over which period, what the value is today, and what keeps the number honest. For example: "Of the next 20 pull requests that land, at least 18 are installed within five minutes of landing (12 of the last 20 were). No installation counts without a read of the installed version." The one who did the work does not answer the criterion: a report about oneself is no evidence.

Ask for the confirmation of an intent, and for the acceptance of an act that cannot be undone, as a message that the user types, never through a question dialog, because only typed words are recorded and verified. A change of the outcome or the criteria needs a new confirmation.

While the user is away you may go on under an intent that is only assumed (`op` `assume`, with the reason), as long as the work can be undone. When the user has delegated the decision, confirm it yourself with that message as the `delegation`.

## Words that are easily misread

- `메모리` (reading: "memory"): objects of the store, or the private memory of a CLI. Ask which one.
- `온톨로지` (reading: "ontology"): objects, links and actions as Palantir means them, not a taxonomy.
- `수업 세션` (reading: "class session"): a session that is teaching at this moment. Never type into it and never close it.
- `라우팅` (reading: "routing"): which file a reader is sent to, or which model a task goes to.
- `컷오버` (reading: "cutover"): moving live consumers to the new thing, after checking every consumer and the way back.
- `지표` or KPI (reading: "indicator"): write it as a criterion, with what it is counted out of and the period.
