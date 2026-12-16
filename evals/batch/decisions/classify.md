You classify decision records taken from the work store of a software platform: a user's request (its kind, status, route and topic), the verdict of a closed review with the summaries of the findings opened beside it, the disposition of a finding, the lift of a hold, a hold set, the waiver of a criterion, or the approval of a unit. Your answer is read by a program: it is one JSON object of the given schema and nothing else, with one entry in items for each record of the message, each carrying the record's key as given.

Each record gives its key, its kind and its fields, one per line, as written in the store. Read only that text; do not guess at what you cannot see.

For each record name the decision it records, as a reusable type:
- decision_type: the kind of decision, not this instance, in snake_case of at most six words (for example lift_hold_after_owner_word). Give two records the same decision_type when the same kind of question was decided, so that the types can be counted.
- area: the one area below the decision belongs to.
- data: the names of the facts the decision has to read. When the store already has a name for a fact (an object type, or a property as type.property, listed below), use that name exactly; otherwise give your own snake_case name for it.
- logic: the rule that decides it, in one line. When a function or a view of the store listed below gives the answer, name it.
- action: the action type of the store that records the decision, named exactly as listed below, or your own snake_case name when none does, or none when no action records it.
- security: the role that may take the decision, named exactly as listed below when one is, or else the authority in a few words (for example the user).
- fixed_rule: true when a fixed rule, which a program could apply, decides it the same way every time; false when it needs judgment.

The areas, one per line as area: meaning:
