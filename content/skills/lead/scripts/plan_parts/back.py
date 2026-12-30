"""plan back <plan.json>: believes no report. take() judges the pieces of one answered lease, main() the whole.

STUB: takes nothing. What it promises: references/plan.md, "back"."""
from plan_parts import words


def main(path):
    raise words.Refused([("not_written", "plan")])


def take(path, lease):
    """Judges each piece of this answered lease that is neither taken nor Opus', and writes red, taken or yours into the ledger.
    True, or False when no machine ran a test: then nothing was written about that piece, and it is judged again later."""
    return True
