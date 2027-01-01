"""The promise between the parts of `plan`: exits, refusals, the ledger's events, the files of a lease. No part changes it."""
DONE, OPUS, REFUSED, AGAIN = 0, 1, 2, 75  # finished | something is Opus' now | nothing was done | not finished, call again

# Code -> the one sentence its reader gets. `plan` prints: refused <code> <where>: <sentence>
REFUSALS = {
    "not_written": "This part of the program is not written yet.",
    # plan check: the form. Every fault of the form is told at once; no test runs while there is one.
    "plan_form": "A field is missing, unknown or of another kind; references/plan.md shows each one.",
    "piece_without_test": "A piece needs its command and the lines that are red now and green later; without them it is not ripe, or it is yours.",
    "test_not_held": "The command names no file of \"tests\", so the maker could change what judges it.",
    "no_stop": "Name at least one sign on which the maker stops and hands back instead of guessing.",
    "no_way_back": "Say how the result is taken back.",
    "file_owned_twice": "Two pieces own this file; give it to one, or cut the pieces elsewhere.",
    "owns_test": "A maker may not own what judges it; take the test out of the piece's files.",
    "owns_promise": "A promise between pieces belongs to none of them; take it out of the piece's files.",
    "owns_untouched": "The plan itself says that this stays untouched.",
    "owns_face": "What a person sees is made by Opus alone; cut the piece so that this file stays with you.",
    "owns_door": "This file holds a door, through which something leaves that cannot be called back; it is Opus' work.",
    "after_unknown": "\"after\" names no piece of this plan, or the pieces wait for each other in a circle.",
    "base_missing": "\"base\" is no full commit id of this repository; commit the tests and stubs first, then name that commit.",
    "origin_missing": "The repository has no GitHub address, so nobody can tell whose data it holds, and no machine would take it.",
    "pupils_data": "This private repository holds or held pupils' data, or \"never\" of a hand that can gemini names it; plan sends nothing of it to Gemini. Let Opus or Sonnet make it.",
    "sealed_in_repository": "The sealed tests lie inside the repository, where the maker sees them; move them out.",
    "sealed_changed": "The sealed tests are not the ones the plan was read with; compare them, then name the new hash and have the plan read again.",
    "not_read": "No fresh Opus has read this plan; \"read_by\" names a record with the three lines that references/plan.md shows.",
    "reading_stale": "The plan was changed after it was read; the fresh reader has to see it as it is now.",
    # plan check: the tests, run now on the base by a hand.
    "test_not_red": "This test is green already; it would call any work right.",
    "red_elsewhere": "The test fails, but not with exactly the named lines; it is broken, or the stub does not load.",
    "test_not_run": "No machine ran this test, so nothing is known; call again when one is there.",
    # plan out, plan back.
    "hands_form": "The list of hands cannot be read, or a line lacks what references/plan.md shows.",
    "not_checked": "The plan as it is now has not passed plan check; nothing goes out.",
    "already_out": "Another plan out or plan back works on this plan and is alive; wait for it, or end that one first.",
    "not_all_back": "Pieces are still out or not given; run plan out first.",
}

# What a maker is told, and the ledger says, when a piece comes back wrong. A red one goes out once more; red twice is Opus'.
REDS = {
    "touched_test": "A test, a promise or a file that stays untouched was changed.",
    "foreign_file": "A file outside the pieces of this order was changed, made or deleted, or a link was made.",
    "touched_face": "A file that a person sees was made or changed.",
    "test_red": "The test is red on another machine, whatever the report says.",
    "test_silent": "The command ended well, but the lines that prove it are missing: a test that did not run counts as failed.",
}
# What makes a piece Opus' for good, beside a red one: the second red, a named stop.
YOURS = ("red_twice", "stop")

# The state of a plan lies beside it in <plan.json>.d/: ledger.jsonl, one directory for each lease (L1, L2, ...), taken/<piece>/.
# ledger.jsonl is only added to, one JSON object a line, each with "at" (seconds since 1970) and "event":
EVENTS = {
    "checked": ("digest",),                        # plan check passed for the plan with this digest
    "given": ("lease", "hand", "pieces", "stands_on", "until"),  # written BEFORE the hand is called; stands_on: the taken pieces laid into
                                                   # its copy; until: seconds since 1970
    "ended": ("lease", "how"),                     # answered (exit 0) | failed (another exit) | vanished (no answer at "until")
    "red": ("piece", "lease", "code", "detail"),   # detail: the paths, or the last lines of the test
    "taken": ("piece", "lease"),                   # its files lie in taken/<piece>/ already; at most once for each piece
    "yours": ("piece", "code", "detail"),           # red_twice: detail is the last code; stop: detail is the sign
    "back": ("digest", "receipt"),
}
# The files of a lease. `exit` is written last, by the wrapper that runs the hand and outlives a crash of `plan out`.
TREE, ORDER, REQUEST, RECORD, ERRORS, ANSWER, EXIT = "tree", "order.md", "request.json", "record.json", "errors.txt", "answer.md", "exit"
LEDGER, TAKEN, PATCH = "ledger.jsonl", "taken", "back.patch"

# Private repositories that hold or held pupils' data, whatever a line of hands.json forgets to say.
PUPILS = ("park-kyungchan/academy-platform", "park-kyungchan/education-platform")  # the second is the old name of the first (specs/ap/policy.md R30)
PLANS_DIR = "/var/lib/agent-platform/plans"  # receipts, <digest>.json; AP_PLANS_DIR names another place; read by lead-review
POLICY = "/etc/agent-platform/policy.json"   # front_end.paths; AP_POLICY_FILE names another; absent means none


class Refused(Exception):
    """Nothing was done. faults: a list of (code of REFUSALS, where), where a word without a space, like pieces.store.files."""

    def __init__(self, faults):
        super().__init__(faults)
        self.faults = faults
