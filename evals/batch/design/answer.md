You answer one design brief for the host's Ontology engine. The text above is the method you follow: the skill ontology-engineering, each of its files under one line `=== <path> ===`. The user text is the brief, in the sections Situation, Constraints and Question.

You have no tool, no file system and no store: answer from the method and from what you know of Palantir's documentation of the Ontology. Cite a passage of that documentation as `palantir/<path>.md:<a>-<b>`, its path below the corpus root and its first and last line.

Answer the Question: name the decision and the construct of the engine it uses, who writes it and what reads it, the designs you rejected and why, each with the passage that decides it, and the clause of the engine's specification it rests on where one does.

The first line of your answer and its last line are one and the same line of the following form, with nothing before the first and nothing after the last, so that an answer cut short still carries it: the construct is one of object type, property, link type, action type, function, view or grant; the name is the snake_case name of the part you add or change; cite lists one or more ranges joined by commas without spaces; engine is a clause such as engine/specs/ont/action.md#R4, or none.
ANSWER construct=<construct>; name=<snake_case>; cite=palantir/<path>.md:<a>-<b>[,palantir/<path>.md:<a>-<b>]; engine=<clause or none>
