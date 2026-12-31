#!/usr/bin/env python3
"""The trace between the requirements of specs/ap/ and the tests that cite them.

Usage: check-spec-trace.py [<repository root>]   (default: the current directory)
       check-spec-trace.py --wrap [<file>...]     (default: changed lines of specs)

A requirement is a line of a tracked specs/ap/**/*.md file that begins with a dash, a space,
R and digits, an optional ' [draft]' tag, and a colon; its id is the file's path, '#' and
R<digits>. A citation is the word 'spec:', a space and such an id, in a tracked file that is
not Markdown. A draft requirement (`- R<n> [draft]:`) reserves a contract clause in a pure
spec-first PR: its id is validated for uniqueness and may be cited, and it is never untested
until `[draft]` is removed. A retired requirement is one whose whole text is one sentence
that begins 'Retired with' (its number is kept, never reused): no test cites it, and it is
never untested.

A reference is a path 'specs/<chars>.md' (chars of A-Za-z0-9_./-, not preceded by one of
them) in a line of a tracked specs/**/*.md file, optionally followed directly by '#R<n>',
then an optional backtick, then an optional list ' R<n>' joined by ',', ', and', ', or',
' and', ' or' or ' to' (each followed by ' R<n>'). Its target is the path, with 'engine/'
before it when the text before the path ends with 'engine ' or 'engine `'. A path holding
'*' or '<' is no reference. A target that is not a tracked file is reference_missing with
the target; otherwise each number written (both ends of a 'to', not those between) that is
not a requirement of the target (draft and retired ones count) is reference_missing with
the target, '#' and R<n>. References are not counted as citations.

Rules before the code that is hard to undo (specs/ap/ci.md R18): a change of a guarded path (GUARDED,
Markdown apart) does not bring its own rules. They land first, alone, as a draft, accepted by a fresh
run of another model family; the change with the code removes '[draft]' and brings the tests. So, in the
specifications that such a change touches, engine/specs/ included, a new active rule and a new draft are
rule_not_accepted, a rule that is gone without 'Retired with ...' is rule_removed, and an active rule
whose place another text took is a line 'notice: rule_rewritten@<file>#R<n>', which is no fault; a
guarded path that is gone from the tree is guarded_path_gone. Without a base nothing is compared.

That is only a part of the order of spec and code. The skill lead (step Spec) puts the rules first for
all work that is hard to undo, security, delivery and a deletion of data among it, and for a contract
that two workers share. This script does not see those, nor who accepted a draft, nor behaviour that
changes without a rule: the reviewer does.

In every change a list item of specs/ or engine/specs/ that starts like a rule in another spelling is
rule_misspelled, with its file and line: no check would read it as a rule.

Faults, one line each, sorted: requirement_untested, citation_missing, citation_retired,
requirement_duplicate, reference_missing, rule_not_accepted, rule_removed, guarded_path_gone,
rule_misspelled, not_wrapped; the notices come after them. The last line counts requirements, citations and errors; exit 1 on a fault, 0 without one,
2 when the files cannot be listed, the base cannot be compared or the argument is bad. Reads only
the tracked files and the base; writes nothing. Every path under engine/ is skipped as a source
of requirements, citations and references, but for R18 and the spelling: the Ontology engine's citations name the
engine's own specifications. A tracked engine/ file is still a target of a reference.
"""
import os
import re
import stat
import subprocess
import sys
from collections import Counter
from pathlib import Path

REQ_RE = re.compile(r"^- R([0-9]+)( \[draft\])?:")
# A retired requirement: its number and one sentence, "Retired with <what retired it>."
RETIRED_RE = re.compile(r"^- R[0-9]+: Retired with [^.]+\.$")
CITE_RE = re.compile(r"spec: (specs/[^\s#]+\.md)#R([0-9]+)")
# A reference in a specification: a path, an optional '#R<n>', an optional backtick, an optional list of R<n>.
REF_RE = re.compile(
    r"(?<![A-Za-z0-9_./-])(specs/[A-Za-z0-9_./-]*\.md)(?:#R([0-9]+))?`?"
    r"((?: R[0-9]+)(?:(?:,|, and|, or| and| or| to) R[0-9]+)*)?"
)
REF_NUM_RE = re.compile(r"R([0-9]+)")
# The Ontology engine's tree, with specifications and citations of its own.
SKIPPED = "engine/"
# Paths whose change is hard to undo: their rules land before their code (specs/ap/ci.md R18, with the numbers).
GUARDED = ("ontology/work.schema.json", "engine/", "host/etc/agent-platform/policy.json")
RULE_RE = re.compile(r"^- R([0-9]+)( \[draft\])?:(.*)$")
# A list item that starts like a rule: a number, perhaps a draft tag, a colon, in any marks and capitals.
RULE_LIKE_RE = re.compile(r"^\s*[-*+]\s*[*_`]*R[0-9]+[\s*_`()\[\]]*(draft[\s*_`()\[\]]*)?:", re.IGNORECASE)
WRAP_AT = 300
ABBR_RE = re.compile(r"(?:^|[\s(`\"])(e\.g|i\.e|etc|vs|cf|no|dr|mr|mrs|ms|st|jr|sr|pp?|sec|fig)\.$", re.I)
BLOCK_RE = re.compile(r"^(?:[-*+]\s|#|\||>\s|```|~~~|[0-9]+\.\s)")
PREFIX_RE, FENCE_RE, TICKS_RE = re.compile(r"^(\s*(?:(?:[-*+]|[0-9]+\.)\s+)?)"), re.compile(r"^\s*(`{3,}|~{3,})"), re.compile(r"`+")

def _close_ticks(s, i):
    end = TICKS_RE.match(s, i).end()
    return next((m.end() for m in TICKS_RE.finditer(s, end) if m.end() - m.start() == end - i), len(s))

def _split(s, stop, start=0):
    n, i, prev, out = len(s), start, 0, []
    while i < n:
        c, cut = s[i], None
        if c == "`":
            i = _close_ticks(s, i)
            continue
        if (c == "[" and (cl := s.find("](", i + 1)) != -1 and s.find("[", i + 1, cl) == -1
                and (end := s.find(")", cl + 2)) != -1):
            i = end + 1
            continue
        if c == '"':
            j = i + 1
            while j < n and s[j] != '"':
                j = _close_ticks(s, j) if s[j] == "`" else j + 1
            cut = j if j < n and stop == "." and j > i + 1 and s[j - 1] == "." and s[j + 1:j + 2] == " " else None
            if cut is None:
                i = (i if j == n else j) + 1
                continue
        elif c == stop and s[i + 1:i + 2] == " " and (
            stop != "." or not ((i > 0 and s[i - 1] == ".") or ABBR_RE.search(s[:i + 1]))):
            cut = i
        if cut is not None and (after := s[cut + 2:]).strip() and not BLOCK_RE.match(after.lstrip(" ")):
            out.append(s[prev:cut + 1])
            prev = i = cut + 2
            continue
        i += 1
    return out + ([s[prev:]] if s[prev:] else [])

def wrap_line(line):
    if len(line) <= WRAP_AT or line.lstrip().startswith(("|", "#", ">")):
        return [line]
    start, out = PREFIX_RE.match(line).end(), []
    for k, sent in enumerate(_split(line, ".", start)):
        pfx = "" if k == 0 else " " * start
        out += [pfx + sent] if len(pfx + sent) <= WRAP_AT else [
            (pfx if j == 0 else " " * start) + sub for j, sub in enumerate(_split(sent, ";", start if k == 0 else 0))]
    return out

def _unfenced(lines):
    fence = None
    for no, line in enumerate(lines, 1):
        fm, hit = FENCE_RE.match(line), fence is not None
        if fm and fence is None:
            fence, hit = fm.group(1), True
        elif fm and fm.group(1)[0] == fence[0] and len(fm.group(1)) >= len(fence) and not line[fm.end():].strip():
            fence, hit = None, True
        yield no, line, hit

def changed_specs(root):
    if (base := base_commit(root)) is None: return {}
    if (raw := git_text(root, "diff", "--no-renames", "--name-status", "-z", base)) is None: return None
    parts, out = [p for p in raw.split("\0") if p], {}
    for st, rel in zip(parts[::2], parts[1::2]):
        if st[0] != "D" and is_any_spec(rel):
            if (old := "" if st[0] == "A" else git_text(root, "show", f"{base}:{rel}")) is None:
                return None
            out[rel] = set(old.split("\n"))
    return out

def not_wrapped(root):
    if (changed := changed_specs(root)) is None:
        return None
    faults = []
    for rel, old in sorted(changed.items()):
        if (lines := read_lines(root, rel)) is None:
            return None
        faults += [f"not_wrapped@{rel}:{no} python3 ci/check-spec-trace.py --wrap"
                   for no, line, hit in _unfenced(lines) if not hit and line not in old and wrap_line(line) != [line]]
    return faults

def wrap_text(text, old):
    """The text with its long lines wrapped, but those that stand in old (None: every line)."""
    return "\n".join(line if hit or (old is not None and line in old) else "\n".join(wrap_line(line))
                     for _, line, hit in _unfenced(text.split("\n")))

def wrap_staged(root):
    """--wrap-staged, for the installed copy beside the commit hook: wraps the staged specifications of a commit.

    Only the lines that the base lacks, in a repository whose own check has this rule. The working file follows when it
    is the staged one; Git writes it. Nothing is done, and the push asks (./check quick), where a repair could go wrong:
    in a merge, for `git commit <path>` (its index is not the one that stays) and for a stage, whose hook the door runs
    outside the stage. The answer is always 0: this repairs and judges nothing.
    """
    if (os.environ.get("GIT_CONFIG_COUNT") or os.path.basename(os.environ.get("GIT_INDEX_FILE", "")).startswith("next-index-")
            or git_text(root, "rev-parse", "--verify", "--quiet", "MERGE_HEAD") is not None
            or "def wrap_line" not in (git_text(root, "show", ":ci/check-spec-trace.py") or "")
            or (base := base_commit(root)) is None):
        return 0
    staged = git_text(root, "diff", "--cached", "--no-renames", "--name-only", "--diff-filter=ACM", "-z") or ""
    for rel in filter(is_any_spec, staged.split("\0")):
        entry, text = git_text(root, "--literal-pathspecs", "ls-files", "-s", "--", rel), git_text(root, "show", f":{rel}")
        if not entry or not entry.startswith("100") or text is None or "\ufffd" in text:
            continue
        new = wrap_text(text, set((git_text(root, "show", f"{base}:{rel}") or "").split("\n")))
        if new == text:
            continue
        same = git_text(root, "--literal-pathspecs", "diff-files", "--quiet", "--", rel) is not None
        blob = subprocess.run(["git", "-C", str(root), "hash-object", "-w", "--stdin"], input=new.encode(), capture_output=True)
        if blob.returncode == 0 and git_text(
                root, "update-index", "--cacheinfo", f"{entry[:6]},{blob.stdout.decode().strip()},{rel}") is not None:
            if same:
                git_text(root, "checkout-index", "-f", "-u", "--", rel)
            print(f"wrapped@{rel}")
    return 0

def wrap_files(names):
    ch = None if names else changed_specs(Path.cwd())
    if not names and ch is None:
        return unreadable("the base cannot be compared")
    for name, old in ([(n, None) for n in names] if names else sorted(ch.items())):
        path = Path(name)
        try:
            if not stat.S_ISREG(os.lstat(path).st_mode):
                return unreadable(f"not a regular file: {name}")
            text = path.read_bytes().decode("utf-8")
        except (OSError, UnicodeDecodeError) as exc:
            return unreadable(f"{name}: {exc}")
        if (new := wrap_text(text, old)) != text:
            path.write_bytes(new.encode("utf-8"))
            print(f"wrapped@{name}")
    return 0


def unreadable(reason):
    print(f"spec_trace_unreadable {reason}")
    return 2


def tracked_files(root):
    try:
        out = subprocess.run(
            ["git", "-C", str(root), "-c", "core.quotePath=false", "ls-files", "-z"],
            capture_output=True,
            check=True,
        ).stdout
    except (OSError, subprocess.CalledProcessError):
        return None
    return sorted(p.decode("utf-8", "surrogateescape") for p in out.split(b"\0") if p)


def read_lines(root, rel):
    path = root / rel
    try:
        st = os.lstat(path)
    except OSError:
        return None
    if not stat.S_ISREG(st.st_mode):
        return None
    try:
        data = path.read_bytes()
    except OSError:
        return None
    return data.decode("utf-8", "replace").split("\n")


def is_spec(rel):
    return rel.startswith("specs/") and rel.endswith(".md")


def is_any_spec(rel):
    """A specification of this repository or of the engine."""
    return rel.startswith(("specs/", "engine/specs/")) and rel.endswith(".md")


def misspelled(root, listed):
    """rule_misspelled for each list item that starts like a rule and is none to RULE_RE."""
    return [
        f"rule_misspelled@{rel}:{no} write '- R<n>:' or '- R<n> [draft]:'"
        for rel in listed
        if is_any_spec(rel)
        for no, line in enumerate(read_lines(root, rel) or [], 1)
        if RULE_LIKE_RE.match(line) and not RULE_RE.match(line)
    ]


def requirements_of(root, rel, cache):
    """The requirement numbers of a tracked file, draft and retired ones among them."""
    if rel not in cache:
        lines = read_lines(root, rel) or []
        cache[rel] = {m.group(1) for m in map(REQ_RE.match, lines) if m}
    return cache[rel]


def reference_faults(root, tracked, targets):
    """reference_missing for each reference of a specification whose file or requirement does not exist."""
    faults = []
    cache = {}
    for rel in tracked:
        if not is_spec(rel):
            continue
        lines = read_lines(root, rel)
        if lines is None:
            continue
        for no, line in enumerate(lines, 1):
            for m in REF_RE.finditer(line):
                path = m.group(1)
                if "*" in path or "<" in path:
                    continue
                before = line[: m.start()]
                target = f"engine/{path}" if before.endswith(("engine ", "engine `")) else path
                if target not in targets:
                    faults.append(f"reference_missing@{rel}:{no} {target}")
                    continue
                numbers = [m.group(2)] if m.group(2) else []
                numbers += REF_NUM_RE.findall(m.group(3) or "")
                have = requirements_of(root, target, cache)
                for n in numbers:
                    if n not in have:
                        faults.append(f"reference_missing@{rel}:{no} {target}#R{n}")
    return faults


def git_text(root, *words):
    p = subprocess.run(["git", "-C", str(root), "-c", "core.quotePath=false", *words], capture_output=True)
    return p.stdout.decode("utf-8", "replace") if p.returncode == 0 else None


def base_commit(root):
    """The commit a change is compared with, or None (specs/ap/ci.md R18)."""
    if os.environ.get("GITHUB_ACTIONS") == "true":
        event, ref = os.environ.get("GITHUB_EVENT_NAME"), os.environ.get("GITHUB_REF")
        if event != "pull_request" and (event != "push" or ref == "refs/heads/main"):
            return None
        merge = git_text(root, "rev-parse", "--verify", "--quiet", "HEAD^2^{commit}")
        base = git_text(root, "rev-parse", "--verify", "--quiet", "HEAD^1^{commit}") if merge else None
    else:
        base = git_text(root, "merge-base", "refs/remotes/origin/main", "HEAD")
    return base.strip() if base else None


def rules_of(text):
    """(number, state, text) of each rule, whole: the item with its continuation lines, white space folded."""
    rules = []
    lines = None
    blank = False
    for line in (text or "").split("\n"):
        m = RULE_RE.match(line)
        if m:
            lines = [m.group(3)]
            rules.append((m.group(1), bool(m.group(2)), lines))
        elif lines is None:
            continue
        elif not line.strip():
            blank = True
            continue
        elif line.startswith(("- ", "#")) or (blank and not line[0].isspace()):
            lines = None
        else:
            lines.append(line)
        blank = False
    whole = [(number, draft, " ".join(" ".join(lines).split())) for number, draft, lines in rules]
    return [
        (number, "draft" if draft else "retired" if RETIRED_RE.match(f"- R{number}: {text}") else "active", text)
        for number, draft, text in whole
    ]


def compare_rules(before, after):
    """The faults and the notices between two maps of a specification's path to its rules."""
    held = Counter(text for rules in before.values() for _, _, text in rules)
    kept = Counter(text for rules in after.values() for _, _, text in rules)
    faults, notices = [], []
    # The active rules whose text stands in fewer places than before and no longer at their number.
    replaced = set()
    for path, rules in before.items():
        now = {}
        for number, state, text in after[path]:
            now.setdefault(number, {})[text] = state
        for number, state, text in rules:
            there = now.get(number, {})
            states = set(there.values())
            if state == "active" and kept[text] < held[text] and text not in there and "active" in states:
                replaced.add((path, number))
                notices.append(f"notice: rule_rewritten@{path}#R{number}")
            gone = not there or (state == "active" and states == {"draft"})
            if state != "retired" and not kept[text] and gone:
                faults.append(f"rule_removed@{path}#R{number} keep its number: '- R{number}: Retired with <what>.'")
    for path, rules in after.items():
        for number, state, text in rules:
            if state == "retired" or held[text] or (state == "active" and (path, number) in replaced):
                continue
            faults.append(
                f"rule_not_accepted@{path}#R{number} land it first, in a pull request of rules alone, as '- R{number} [draft]:'"
            )
    return faults, notices


def acceptance(root):
    """compare_rules of a change that touches a guarded path; None when its base cannot be compared."""
    base = base_commit(root)
    if base is None:
        return [], []
    listed = git_text(root, "diff", "--no-renames", "--name-only", "-z", base)
    if listed is None:
        return None
    changed = [p for p in listed.split("\0") if p]
    if not any(p.startswith(GUARDED) and not p.endswith(".md") for p in changed):
        return [], []
    specs = [p for p in changed if is_any_spec(p)]
    faults, notices = compare_rules(
        {p: rules_of(git_text(root, "show", f"{base}:{p}")) for p in specs},
        {p: rules_of("\n".join(read_lines(root, p) or [])) for p in specs},
    )
    for path in GUARDED:
        if git_text(root, "ls-tree", "--name-only", base, "--", path) and not git_text(root, "ls-files", "--", path):
            faults.append(f"guarded_path_gone@{path} name its new place in GUARDED of ci/check-spec-trace.py")
    return faults, notices


def main(argv):
    args = argv[1:]
    if args and args[0] == "--wrap":
        return wrap_files(args[1:])
    if args == ["--wrap-staged"]:
        return wrap_staged(Path.cwd())
    if len(args) > 1:
        return unreadable("usage: check-spec-trace.py [<repository root>] | --wrap [<file>...] | --wrap-staged")
    root = Path(args[0]) if args else Path.cwd()
    if not root.is_dir():
        return unreadable(f"root is not a directory: {root}")
    listed = tracked_files(root)
    if listed is None:
        return unreadable("git ls-files failed")
    # Every tracked path is a target of a reference; only those outside engine/ are read as sources.
    targets = set(listed)
    tracked = [f for f in listed if not f.startswith(SKIPPED)]

    # Every id a tracked specs/**/*.md file holds; the traced ones are those of specs/ap/.
    ids = set()
    retired = set()
    draft = set()
    traced = []
    faults = []
    for rel in tracked:
        if not is_spec(rel):
            continue
        lines = read_lines(root, rel)
        if lines is None:
            continue
        seen = set()
        for number, state, _ in rules_of("\n".join(lines)):
            rid = f"{rel}#R{number}"
            if rid in seen:
                if rel.startswith("specs/ap/"):
                    faults.append(f"requirement_duplicate@{rid}")
                continue
            seen.add(rid)
            ids.add(rid)
            if rel.startswith("specs/ap/"):
                traced.append(rid)
                if state == "draft":
                    draft.add(rid)
                elif state == "retired":
                    retired.add(rid)

    cited = set()
    citations = 0
    for rel in tracked:
        if rel.endswith(".md"):
            continue
        lines = read_lines(root, rel)
        if lines is None:
            continue
        for no, line in enumerate(lines, 1):
            for m in CITE_RE.finditer(line):
                citations += 1
                rid = f"{m.group(1)}#R{m.group(2)}"
                cited.add(rid)
                if rid not in ids:
                    faults.append(f"citation_missing@{rel}:{no} {rid}")
                elif rid in retired:
                    faults.append(f"citation_retired@{rel}:{no} {rid}")

    for rid in traced:
        if rid not in cited and rid not in retired and rid not in draft:
            faults.append(f"requirement_untested@{rid}")

    faults.extend(reference_faults(root, tracked, targets))
    faults.extend(misspelled(root, listed))
    if os.environ.get("GITHUB_ACTIONS") != "true" and base_commit(root) is None:
        print("check-spec-trace: no base commit (refs/remotes/origin/main); not_wrapped and acceptance comparisons left out", file=sys.stderr)
    if (wrapped := not_wrapped(root)) is None:
        return unreadable("the base cannot be compared")
    faults.extend(wrapped)
    accepted = acceptance(root)
    if accepted is None:
        return unreadable("the base cannot be compared")
    faults.extend(accepted[0])

    for f in sorted(set(faults)) + sorted(set(accepted[1])):
        print(f)
    errors = len(set(faults))
    print(f"spec-trace: {len(traced)} requirements, {citations} citations, {errors} errors")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
