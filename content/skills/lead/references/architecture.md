# An architecture: brought forth, written down, proved, changed

Part 1 goes to draft B of the [road](road/README.md), and nothing else of this file: parts 2 to 5 already name answers, and a draft that has read them proves nothing. You read them once your own `sealed` is written. In part 1 and in the prompts a *door* is an opening left for later; everywhere else it is the one way out.

## 1. The text for draft B

<!-- method: from here -->
An architecture is one answer, given for every fact the program must keep: WHO ALONE DECIDES IT, one decider for each WHAT (its grain: each seat, each film, each account), and how far may everybody else lag behind. That, what was given out to others, and what nobody wrote down, cannot be changed cheaply later. Everything else (language, database product, cut into services, cloud) costs only code to change, and code is cheap now: take the plainest and do not discuss it.

1. **Play eight scenes before you draw anything**, with named people, minute by minute. The words leave most of this out; the scenes find it.
   (a) The empty evening: ten people, nobody else there yet. Why do they come, what do they use today, why do they come back? (b) An ordinary day, to its very end. (c) The worst minute, when all want the same thing at once. (d) Two people want what only one can have. (e) An outside party falls silent halfway. (f) Somebody means harm; also by crowding the door at an announced hour, also from inside. (g) What was done comes back: revoked, returned, found again, clawed back, freed. (h) Two years later: he leaves, wants to be forgotten, disputes what happened; the rules have changed since.
2. **Look for kin by the collision, not by the subject.** Who had the same collision at the greatest size (a doctor's appointment is a concert ticket is a hotel bed)? What did they CHANGE, and what did it cost them? Each great migration is a decision that was ruinous to get wrong.
3. **The table of facts.** One row each: fact | grain of its decider: where is it really decided today, by whose right? never put it elsewhere because that is convenient | the promise never broken, and who is hurt | how old may others see it, and WHAT THE PERSON SEES MEANWHILE (waits / asked for, not yet done / done, perhaps corrected / his own copy is the truth) | when the parts cannot reach each other: refuse, wait, or go on and mend | who must not see it | what ends or frees it | which number makes ONE grain hotter. The column in capitals is the architecture of the front end.
4. **Lay the rows against each other.** Walk the longest path through all clocks and rights and add it up: does one row pay out, delete or free what another row still promises? Which act needs two rows at once, and what mends it when only one succeeded?
5. **Find the number that hurts.** It is seldom the number of users. More users usually mean more grains, and that is only money. Look for what makes one grain hotter or one act dearer: the famous one, the crowd in one place, outside parties, kinds and rules, length of history, hands of people for each thousand users. Do the sum at today, at x1000 and in the worst minute, and the money of ONE act at its smallest, middle and largest: who pays, what is left?
6. **Sort the decisions by the price of turning back** in two years with a thousand times the people. Only our code: OPEN, take the plainest, write the reading at which it turns. Data under an old meaning, things others hold (ids, links, keys, installed apps, promises), a right, or a past nobody recorded: DEAR, settle it now. Cheap to leave a door for now: leave the DOOR, build nothing behind it.
7. **A rival that differs in a dear row** (another decider, another thing given up when parted, the work done at another time or place), and the world in which it would win. Out goes what breaks a promise in any scene; then the flatter slope on the number that hurts; then the lighter first day.
8. **Live as one, rehearse as two.** For the first people: one program, one database, and nothing more, unless a scene forces a second (another owner's right, something that must survive the other's death). But the grain's key and a format version stand in every row, id and message from the first day, and the rehearsal, not the service, runs with two partitions, two app versions and a silent provider, and moves a grain while it is in use. The step from one to two is the dear one; from two to a thousand is only buying.
9. **Say what waits,** each with the reading at which it stops waiting, and who is woken at three in the morning.
<!-- method: to here -->

## 2. The table

table.json lies in the program's repository, one row for each fact that somebody decides; a row by which nobody would be hurt goes.

```json
{"fact": "who holds the deposit for this loan", "decider": "one: the licensed provider", "part": "loans/money",
 "grain": "loan", "promise": "it goes back, or both sides see why not", "hurt": "the family that paid",
 "meanwhile": "asked, not yet confirmed | unknown: we are asking the provider", "ends": "returned or settled",
 "data": ["deposit", "deposit_step"]}
```

- **Nine fields, always.** *decider* is a small rule: one; both; one for another until a day. *part* is the piece of code that alone may write *data*, so that a second writer can be found. *grain*: one what? *meanwhile* is what everybody else sees, also when parts are cut off from each other; it is the architecture of the front end. *hurt* is often not the user.
- **Only where it is not the plain case:** read_by (the commonest questions, their key, how old an answer may be); ceiling (measured, and what happens above it: a queue, a slower clock, a copy, a refusal, each with its face); count (the outside count that must agree); mend (what repairs an act over two grains, or "one transaction"); hidden_from; inner (a table of its own, part 3); why and rejected (the loser, with the fact that would turn the choice).
- **A score is a row of equal rank** where the worth is a quality (search, ranking, translation, a tutor): the number, who says it is good, examples nobody may see, the plain way it must beat, the price of one act, and the rule that disposes of what it proposes. A ranking on which somebody's income hangs is a decider.
- **Beside the rows** stand *doors* (every way out that cannot be called back, with the one file that holds its key), *open* (what was left plain, the reading at which it turns, the owner's errands with their days), and the list of acts that change two rows in one transaction: right while they live in one database, and the true price of cutting the program one day.
- **What decides nothing** (storage, queues, copies, indexes, feeds) may be made anew by anybody who has a test, once it has a ceiling and a price for being made again.
- **What cannot be added later,** held against the finished architecture: the grain's key and a format version in every record, id and message; the name of an act, made by the asker, so that a repeat gets the first answer; two times, when it happened and when we learned it; money only added to; whose each datum is; what was shown or offered to whom, and why; a term agreed beforehand for taking back what was given; person, account and payee as three; a first app that already has a face for "I do not know this kind" and "please update".

## 3. The level below

A program of forty systems is a table whose rows have tables; a row shows its parent only decider, promise, meanwhile and door. In the one trial, on paper, 8 to 10 of 18 settled points of a good whole had to change when two of its rows were drawn one level down. After one ruling no fact had two deciders, but finer misfits went on coming: paper settles who decides and what must be recorded, only running rules settle how they work together.

- **Before anything is built, the most entangled pair is drawn one level down:** the two that share the most facts, mostly where money meets a right. What this changes goes up into the whole. Building waits only for the rows it touches. Paper gets one round, and one ruling on all misfits together by a mind that sees the whole and both; this is never handed out. Then one hand builds the pair as one set of pure rules in memory with its laws. Pairs that share little are given out freely.
- **Every fact that crosses is a seam:** its one decider, grain, unit (a share *of what*), all its states, what begins and what ends it, and one worked example with numbers that both sides must reproduce. The examples are the first tests of both. If it runs through the middle of one fact, move the cut instead of writing more seam. **Nobody infers anything from a silence or a gap.** The decider publishes each decision as a dated, numbered row; neighbours act on that alone.
- **A new system on a living whole** gets the present rows as facts with deciders, without the reasons, and returns the rows it adds, the rows it only copies, and the rows whose decider it disputes. A second decider for a fact is refused; two parts that both want to write it get one decider, and the other asks.

## 4. Growth, proved small

| Proof | How | What only it shows |
| --- | --- | --- |
| Ceiling of each hot grain | a rented machine, one grain, the real database: raise until it breaks, and come down again | the wall that no slope foretells: one row stops at some hundred writes a second |
| Slope | a few steps upward, in the crowd and on the worst date, not on average | which grain to drive to its ceiling |
| History | ten years of rows, then the commonest questions, a copy, a restore | plans and backups fail on history, not on people |
| Two writers | the same row, at the database's real isolation | lost changes |
| Mishaps turned up | half of all outside answers lost, on 100 acts | "try again" charges twice, "never again" loses payments, asking under the same name does neither |

- **First day:** deciders, keys, versions, own addresses for all that is given out. **First weeks, in the made world:** the five proofs; the same answers with one share of the data or seven; two versions of the app at once; one grain moved while in use. **Before strangers:** misuse, and the human work for each thousand people.
- **The program itself holds the number it was rehearsed up to.** Beyond it new people wait in a friendly line, and those inside notice nothing. What is given up first is a switch the program pulls. **Below a ceiling** one buys or moves grains: rehearsed, no new design. **At the ceiling of one grain no machine helps;** a rule and a face change (part 5).

## 5. How it is changed

- **Signs:** a reading in *open* turns; mends become frequent; the same two rows change together again and again; a fact has two deciders; you would grade a wish 2 or 3 ([the grades](road/late-wishes.md)); a small standard change, made monthly in a copy by the same cheap worker, has doubled in price.
- **Way:** the rows that change are marked, the rest stays, and the road runs for the marked rows. The new decider runs silent beside the old and is compared; then one grain moves, then more. The old is kept fresh until nobody wants the way back; it is dropped by line 9 of [program.md](program.md), with his word.
- **Every move of data keeps its state beside the data:** which step, which grains are done, the command forward, the command back, since when. Each state must be one the program can live in for a week, because the session that leads the move will die in the middle. Two waits, before the move begins (there four days by default) and before the old form is dropped, save the way back (`palantir/writing/blog/gotham-online-migration-framework-1931fe103cd6.md:162,173`).
