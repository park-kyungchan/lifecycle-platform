"""What check, out and back share: reading a plan and the hands, a clean copy and what lies in it, one run of a test, the ledger.

STUB: each function loads and answers wrongly. The first piece writes it; names, arguments and answers stay as they are."""


def load_plan(path):
    """The plan as a dict. Refused plan_form (where: "plan") when the file is not one JSON object."""
    return {}


def digest(plan):
    """SHA-256 (hex) of the plan without "read_by", as JSON with sorted keys, separators "," and ":", ensure_ascii False, UTF-8."""
    return "stub"


def owns(patterns, path):
    """Whether one of the patterns names the path. A pattern is an exact path, or `dir/**`: everything below dir, never dir itself."""
    return False


def overlap(ours, theirs):
    """Whether some path could be named by both lists of patterns (exact paths and `dir/**`)."""
    return False


def is_face(globs, path):
    """Globs of the policy's kind: `**/` any directories or none, a last `/**` everything below, `*` a part of one name."""
    return False


def faces(repo, base):
    """The globs of what a person sees: front_end.paths of the policy file, and "paths" of ci/front-end.json at base when it is there."""
    return []


def load_hands():
    """The hands of AP_HANDS_FILE, else of ../../assets/hands.json, in their order, without those whose "until" has passed. Refused hands_form
    (where: "hands", or the name of the line)."""
    return []


def repository(repo):
    """owner/name of the remote `origin` when it is a GitHub address, in small letters, else None."""
    return "stub/stub"


def clean_copy(repo, base, dest):
    """Makes dest: a Git repository with exactly the files of base, one commit, the same `origin`, and no other object, branch or file of repo."""


def commit_all(tree):
    """All that lies in a copy becomes its one commit, also what .gitignore names. The index is emptied first (git read-tree --empty): Git else
    trusts size and time, and loses a change of the same length made within the same second."""


def lay(state, tree, piece):
    """Puts the files of this taken piece (a dict of the plan) into the tree: what the tree has of the piece's own files goes, then
    <state>/taken/<id>/ is copied over it, modes too."""


def snapshot(directory):
    """{path: "<mode> <sha256>"} of every file below the directory but .git, found by walking and never by asking Git, so that an ignored
    file is seen too. A link is "link <its target>". The mode is 755 when the owner may run it, else 644."""
    return {}


def sealed_hash(directory):
    """As `cd <dir> && find . -type f -printf '%P\\n' | LC_ALL=C sort | xargs -d '\\n' sha256sum | sha256sum` gives it; None without a file."""
    return "stub"


def run_test(hand, directory, test):
    """One run of test["test"] in the directory by the hand: its "test" words, then <directory> --timeout <test_seconds> -- <command>.
    (answer, last 40 lines), standard output and error together, each line compared whole without the blanks at its end:
    not_run    exit 75
    green      exit 0, every line of test["green"], no line of test["red"]
    silent     exit 0, but not green
    red        another exit, every line of test["red"]
    elsewhere  everything else"""
    return "stub", ""


def hold(state):
    """An open file that locks the state's directory (flock, never waiting) until it is closed or this process dies; no child inherits it. Refused
    already_out (where: "plan") while another one lives."""


def ledger(state):
    """The events of <state>/ledger.jsonl in their order; [] without a file. A last line cut by a crash is no event."""
    return []


def add(state, event, **members):
    """Adds one event with "at", on the disk (fsync) when it returns; makes the directory; a cut last line is ended first, never joined."""
