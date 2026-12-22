# What a rule says, why a call was refused, what a name means: `ap explain`

Purpose: in 14 days agents opened the specifications 662 times to read one rule and 237 times to learn why a call was refused, and read 20 KB for an answer of 1 KB. `ap explain <what>` prints that answer, and a refusal names the command.

## Requirements

- R1: A rule is named as `deliver R83`, `deliver.md R83` or `specs/ap/deliver.md#R83`. The answer is a line with its path, number and commit, then the words of the rule, its further lines included. Of two specifications with one name that of `specs/ap/` is meant, then the engine's; the path names any. A number alone is enough when one specification has it, else the refusal names each. A rule that does not fit ends after a sentence, and the last line says how many bytes are left and how to read them.
- R2: A refusal code is explained by the submission criteria of the schema that have it (the actions and the message, which says what to do) and by the rules that name it between ticks: a rule that says who refuses it and when comes before one that only lists it, at most three. The last line is the next step. What a program prints after `@` is not part of a code.
- R3: An object type, an action, a function or a view of the store is described with its properties or parameters (the required ones first, with a star, each with its type or the values it admits), the codes and roles of an action, the columns of a function or a view, and one example that can be edited and run. A property, a value of an enumeration and a link are answered with the places that have them.
- R4: Another word is refused `unknown_name` (field `what`, exit 2) with `detail.nearest`, at most five names, codes or specifications that hold the word or differ from it by the fewest letters.
- R5: An answer is plain text of at most 1,536 bytes, for every name, code and rule of the installed commit.
- R6: The specifications (`specs/`, `engine/specs/ont/`) and the schema (`ontology/work.schema.json`) are read by one `git grep` from the clone delivery works in, at the commit this `ap` was built from, or, when the build names none or the clone lacks it, at the one the record of the last delivery names. With `--here`, and on a host without that clone, they are those of `HEAD` of the repository of the working directory, which is what an author or a reviewer of a change wants. The first line of an answer says which. Neither is `source_unreadable` (field `repository`, exit 2). No store, model or network is asked and nothing is written.
- R7: A refusal that a verb of `ap` prints has a member `explain` in `error`, `ap explain <code>`, when a specification or the schema of the installed commit names its code. The search is one `git grep` and no call of the store. The codes `usage`, `invalid_input`, `input_too_large`, `io_error` and `process_failed`, which many rules share, and a host without the clone have none. The other members of the refusal do not change.
- R8: The arguments are `--here`, first and at most once, then the words of the question, at most 200 bytes without a control character, none of which begins with `-`; any other form is `usage` (field `args`, exit 2).

## Interface

`ap explain [--here] <rule | refusal code | name>`. Exit 0 with the answer on standard output, 2 with the refusal on standard error.

## Why Git and not the program

The texts are 3.1 MB in 59 files, a fifth of the program again. As sources of the build they would also make every change of a specification a new program: of the 437 merges of the 14 days before 2026-12-22, 41 changed `specs/ap/` and nothing the build of `ap` reads. The clone is on the host already, holds every commit and answers in 50 ms.

## Not included

- No outline of a specification, no search by a phrase, no text of a test: `git grep` gives them.
- No store of explanations: a rule has one text, in Git, beside its tests.
