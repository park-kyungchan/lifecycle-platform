#!/usr/bin/env python3
"""Source check for content/: the shared instructions every coding CLI loads.

Fails the build when (1) SHA256SUMS (when present) and the files disagree, (2) always-loaded text (AGENTS.md, skill frontmatter)
carries a value that changes over time, (3) an owned file names a model, (4) a file that content/ routes a reader to
does not exist, (5) a path is elided or points into a main checkout's files, (6) OFFICIAL-DOCS.md does not name the
corpus's route table ROUTES.md (or, where the corpus is present, that file is not at its root), or holds a route row of
its own, (7) a file names a retired name (RETIRED_NAMES), (8) a file names the legacy memory service (RETIRED_MEMORY,
without case), (9) AGENTS.md holds a table, or, on the host, names an absolute path that does not exist, (10) a rule
that only the owner may change has left its file (OWNER_RULES), (11) the text quotes a verb, a word or a flag that the
help of `ap` does not have, a function, a view, an action or a parameter that ontology/work.schema.json does not have,
or a name that neither the schema nor the source holds, (12) prose states a volatile operational value (a cloud
location, an amount, a price) with no dated source and no waiver, or one such value stands in two files
(specs/content/volatile-facts.md). Requirements: specs/content/agents-file.md. It also prints the total and per-file
sizes of the Markdown of content/.
Reads the repository, and the corpus and the host's paths when they are present. Run: python3 -I -B ci/check-content.py
"""
import hashlib
import json
import os
import re
import subprocess
import sys
from datetime import date, datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent / "content"
INSTALLED = "/root/.agents/"
MODEL = re.compile(r"\b(gpt-\d[\w.-]*|muse-[a-z]+-\d[\w.]*|claude-(?:opus|fable|sonnet|haiku)[\w.-]*|gemini-\d[\w.-]*|Gemini \d \w+|Opus|Sonnet|Haiku|Fable)\b", re.I)
CHANGING = {
    "date": re.compile(r"\b20\d\d[-/]\d\d[-/]\d\d\b|\b(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)[a-z]*\.? ?\d{1,2}\b"),
    "version": re.compile(r"\b\d+\.\d+\.\d+\b|\bv\d+(?:\.\d+)*\b"),
    "token window": re.compile(r"\d{3,}k\b|\b\d+M\b|\b\d{1,3}(?:,\d{3})+ tokens\b"),
    "effort": re.compile(r"\beffort (?:low|medium|high|xhigh|max)\b|/(?:low|medium|high|xhigh)\b"),
    "pane or session id": re.compile(r"\bw[0-9A-Za-z]{1,4}:[pt]\d+\b|\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b"),
    "git sha": re.compile(r"\b[0-9a-f]{40}\b|`[0-9a-f]{7,12}`"),
}
# Names removed from the repository (skills, files): a file under content/ that still names one is a route to nothing.
# A later removal adds its names here; the rule stays the one fault `retired_name`.
RETIRED_NAMES = ["lessons-loop", "hindsight-control", "memory/README.md", "publish-memory", "evaluate-memory", "explain-precisely", "herdr-hermes", "evals/instructions"]
# The legacy memory service: long-term memory is off until the user deploys it anew (specs/content/agents-file.md R8),
# so no file under content/ names the retired service, in any case of its letters.
RETIRED_MEMORY = re.compile("hindsight", re.I)
errors = []


def fail(code, path, detail, where="content/"):
    errors.append(f"{code}@{where}{path}: {detail}")


owned = sorted(str(p.relative_to(ROOT)) for p in ROOT.rglob("*") if p.is_file() and p.name not in ("SHA256SUMS", "README.md"))
sums_file = ROOT / "SHA256SUMS"
if sums_file.exists():
    listed = {}
    for line in sums_file.read_text().splitlines():
        digest, name = line.split("  ", 1)
        listed[name] = digest
    for name in owned:
        if name not in listed:
            fail("file_not_in_sha256sums", name, "add it to SHA256SUMS")
        elif hashlib.sha256((ROOT / name).read_bytes()).hexdigest() != listed[name]:
            fail("sha256_mismatch", name, "regenerate SHA256SUMS")
    for name in listed:
        if name not in owned:
            fail("sha256sums_names_missing_file", name, "remove the line or restore the file")

texts = {name: (ROOT / name).read_text(encoding="utf-8") for name in owned if name.endswith((".md", ".json"))}
# A file name of the corpus of design sources is a citation, not a model assignment.
CORPUS_PATH = re.compile(r"`docs/[^`\s]+`")
for name, text in texts.items():
    for m in MODEL.finditer(CORPUS_PATH.sub("``", text)):
        fail("model_name_in_content", name, f"'{m.group(0)}': the policy file and the pickers name models, not the shared instructions")
    always = text if name == "AGENTS.md" else ""
    if name.endswith("/SKILL.md"):
        fm = re.match(r"---\n(.*?)\n---", text, re.S)
        always = fm.group(1) if fm else ""
        if not fm:
            fail("skill_without_frontmatter", name, "a SKILL.md starts with a --- name/description --- block")
    for kind, rx in CHANGING.items():
        for m in rx.finditer(always):
            fail("changing_value_in_always_loaded_text", name, f"{kind} '{m.group(0)}'")
    # Every route must lead to a file: installed paths, relative links, and bare reference names.
    for m in re.finditer(re.escape(INSTALLED) + r"((?:runtime-references|skills)/[\w./-]*\w)", text):
        target = m.group(1)
        if not (ROOT / target).exists():
            fail("route_to_missing_file", name, f"{INSTALLED}{target}")
    prose = re.sub(r"`[^`\n]*`", "", text)  # a link written inside inline code is an example, not a route
    for m in re.finditer(r"\]\((?!https?:|#)([^)\s]+)\)", prose):
        if not (ROOT / name).parent.joinpath(m.group(1).split("#")[0]).exists():
            fail("broken_relative_link", name, m.group(1))
# Every file under content/, README.md included (it is not an owned file, but a reader loads it); the retired names are
# looked for in every file but the list of checksums, the legacy memory service in every file.
for name in sorted(str(p.relative_to(ROOT)) for p in ROOT.rglob("*") if p.is_file()):
    for number, line in enumerate((ROOT / name).read_text(encoding="utf-8", errors="replace").splitlines(), 1):
        for retired in RETIRED_NAMES if name != "SHA256SUMS" else ():
            if retired in line:
                fail("retired_name", f"{name}:{number}", retired)
        for m in RETIRED_MEMORY.finditer(line):
            fail("retired_memory_named", f"{name}:{number}", f"'{m.group(0)}': the legacy memory service is retired; long-term memory is off until the user deploys it anew")


def has_section(target, number):
    return re.search(rf"^## {number}\. ", texts.get(target, ""), re.M) is not None


for name, text in texts.items():
    for m in re.finditer(r"`(?:/root/\.agents/)?(?:runtime-references/)?([A-Za-z][\w-]*\.md)` section (\d+)", text):
        target = "AGENTS.md" if m.group(1) == "AGENTS.md" else "runtime-references/" + m.group(1)
        if not has_section(target, m.group(2)):
            fail("route_to_missing_section", name, f"{m.group(1)} section {m.group(2)}")
    for m in re.finditer(r"\b[Ss]ection (\d+) (?:below|above)", text):
        if not has_section(name, m.group(1)):
            fail("route_to_missing_section", name, f"section {m.group(1)} of this file")
references = {p.name for p in (ROOT / "runtime-references").iterdir()}
for name in [n for n in texts if n.endswith(".md")]:
    for m in re.finditer(r"`([A-Za-z][\w-]*\.md)`", texts[name]):
        token = m.group(1)
        if "_" in token or token in ("STATE.md", "TASK.md", "STRATEGY.md", "LENS.md", "SKILL.md", "MEMORY.md", "AGENTS.md", "CLAUDE.md", "GEMINI.md", "README.md", "REVIEW.md", "ROUTES.md"):
            continue
        if token not in references:
            fail("route_to_missing_reference", name, f"`{token}` is not in content/runtime-references")

# The samples of the report skill pass its own width check: a line over 80 columns, a box off its border, a fence
# never closed or a Markdown table there would be copied into messages by every CLI that reads the sample.
REPORT_SAMPLE = "skills/report/references/board-sample.md"
sample = subprocess.run([sys.executable, "-I", "-B", str(ROOT / "skills/report/scripts/width.py")], input=texts.get(REPORT_SAMPLE, ""),
                        capture_output=True, text=True, timeout=60)
for found in sample.stdout.splitlines() or ([f"width.py exited {sample.returncode}: {sample.stderr.strip()[-200:]}"] if sample.returncode else []):
    fail("report_sample_width", REPORT_SAMPLE, f"{found}: see the rules at the top of the file")
# The rules that only the owner may change (specs/content/agents-file.md R10). Each is named by a few words that stand in one
# line of its file; the sentence around them is free. A pull request that takes a rule out changes this table in the open.
OWNER_RULES = (
    ("AGENTS.md", "no credential is printed or written", ("never", "credentials", "anywhere")),
    ("AGENTS.md", "another agent's session is not touched", ("never", "another agent", "session", "worktree")),
    ("AGENTS.md", "global configuration is not edited to find one's way", ("never", "global config")),
    ("AGENTS.md", "no private data enters a public repository", ("public repositories", "never", "student", "private data")),
    ("AGENTS.md", "only the policy file admits models", ("models: only", "/etc/agent-platform/policy.json", "admits")),
    ("AGENTS.md", "the reviewer is of another model family", ("reviewer", "another model family")),
    ("AGENTS.md", "the first-class languages", ("rust", "typescript", "python", "first-class")),
    ("AGENTS.md", "write to the user in Korean", ("write to the user in korean",)),
    ("AGENTS.md", "long-term memory is off", ("long-term memory", "off", "no memory tool")),
    ("AGENTS.md", "SSH host keys and the Tailscale boundary stay", ("keep", "ssh host-key", "tailscale boundary")),
    ("AGENTS.md", "the recovery copy is verified before a deletion", ("verify", "recovery copy", "before deleting")),
    ("AGENTS.md", "what only the user can accept", ("only the user", "cannot be undone", "sign in", "pay", "change the goal")),
    ("AGENTS.md", "an approval covers only the act it names", ("an approval covers only", "act", "target", "covers only what can be undone")),
    ("AGENTS.md", "hard-to-undo changes get a reviewed design", ("hard to undo", "policy file", "whole host", "reviewed design")),
    ("skills/lead/SKILL.md", "policy and whole-host designs are reviewed", ("reviewed design", "policy file", "whole host")),
    ("skills/lead/SKILL.md", "a counsel does not replace the user's word", ("counsel", "never stands in for the user")),
    ("skills/lead/references/interview.md", "confirmations come as typed messages", ("confirmation", "cannot be undone", "message that the user types", "never through a question dialog")),
    ("skills/ontology-engineering/SKILL.md", "the user accepts a schema version in a typed message", ("schema version", "only after the user accepted", "typed message")),
    ("skills/agy-print/SKILL.md", "a review or design run never skips permission prompts", ("review", "design", "never", "skips permission prompts")),
    ("AGENTS.md", "a stop overrides", ("stop", "overrides")),
    ("skills/lead/SKILL.md", "an approval covers the act it names", ("approval", "only", "act", "target")),
    ("skills/lead/SKILL.md", "what only the user can give", ("never yours", "payment", "cannot be undone", "deletion")),
    ("skills/lead/references/judging.md", "what always blocks a change", ("always block", "loss or exposure of data", "credential", "weakened")),
    ("skills/claude-print/SKILL.md", "a headless prompt is not recorded as the user's words", ("AP_REQUEST_SKIP=1", "words of the user")),
    ("skills/claude-print/SKILL.md", "no secret and no student name in a prompt", ("no credential", "student name")),
    ("skills/agy-print/SKILL.md", "no secret and no student name in a prompt", ("no credential", "student name")),
)
for name, rule, words in OWNER_RULES:
    if not any(all(w.lower() in line.lower() for w in words) for line in texts.get(name, "").splitlines()):
        fail("owner_rule_missing", name, f"{rule}: no line holds {', '.join(repr(w) for w in words)}")

# A section of the README of `ap` that content/ names by its heading must exist.
CRATE = ROOT.parent / "crates/ap"
headings = set(re.findall(r"^## (.+?)\s*$", (CRATE / "README.md").read_text(), re.M))
if not headings:
    fail("ap_interface_unreadable", "SHA256SUMS", "no `##` heading of the README of `ap` was found")
QUOTED = r'"([^"\n]+)"'
QUOTED_LIST = QUOTED + r'(?:(?:,|,? and|,? or) ' + QUOTED + r')*'
SECTION_REFERENCES = (  # `crates/ap/README.md` "A" and "B" | README sections "A" | section "A" of `crates/ap/README.md`
    r"`crates/ap/README\.md`,? (?:sections? )?(" + QUOTED_LIST + ")",
    r"\bREADME,? (?:sections? )?(" + QUOTED_LIST + ")",
    r"\bsections? (" + QUOTED_LIST + r") of `crates/ap/README\.md`",
)
for name, text in texts.items():
    line_of = lambda at: text.count("\n", 0, at) + 1
    for rx in SECTION_REFERENCES:
        for m in re.finditer(rx, text):
            for quoted in re.finditer(QUOTED, m.group(1)):
                if quoted.group(1) not in headings:
                    fail("unknown_readme_section", f"{name}:{line_of(m.start(1) + quoted.start())}", f'"{quoted.group(1)}"; the headings of crates/ap/README.md: {", ".join(sorted(headings))}')

# What the text quotes exists as quoted (specs/content/agents-file.md R11). Quoted is what stands in backticks or in a fence.
SCHEMA_PATH = ROOT.parent / "ontology/work.schema.json"
SOURCES = ("crates/ap/src", "engine/crates", "scripts", "content")  # where a code or a member that is no schema name is a literal
FOREIGN_NAMES = {"academy_operations"}  # a server of another repository, which this check cannot read


def quoted_code(text):
    """(line number, code) of every inline code span and of every line of a fence."""
    fenced = False
    for number, line in enumerate(text.splitlines(), 1):
        if line.lstrip().startswith(("```", "~~~")):
            fenced = not fenced
        elif fenced:
            yield number, line
        else:
            for m in re.finditer(r"`([^`]+)`", line):
                yield number, m.group(1)


def ap_usage():
    """Per verb of `ap`, the words of its usage lines and the long flags of its whole help text, read from the crate."""
    words, flags = {}, {}
    for path in sorted((CRATE / "src").rglob("*.rs")):
        for literal in re.findall(r'"(Usage: ap (?:[^"\\]|\\.)*)"', path.read_text(encoding="utf-8"), re.S):
            literal = literal.replace("\\n", "\n")
            for line in literal.splitlines():
                m = re.match(r"(?:Usage:| {6}) ap ([a-z][\w-]*)(.*)", line)
                if not m:
                    break
                shown = re.sub(r"<[^|>]*>|< request\.json", " ", m.group(2))  # a placeholder is no word; `<start|close>` is two
                words.setdefault(m.group(1), set()).update(re.findall(r"(?<![\w-])[a-z][\w-]*", shown))
                flags.setdefault(m.group(1), set()).update(re.findall(r"(?<![\w-])--[a-z][\w-]*", literal))
    return words, flags


def names_of(node, found):
    """Every key and every one-word string of the schema: types, properties, parameters, actions, functions, codes, values."""
    if isinstance(node, dict):
        for key, value in node.items():
            found.add(key)
            names_of(value, found)
    elif isinstance(node, list):
        for value in node:
            names_of(value, found)
    elif isinstance(node, str) and re.fullmatch(r"\w+", node):
        found.add(node)
    return found


literals = []


def in_source(word):
    """Whether the source holds the word as a literal of its own; the source is read only when a name needs it."""
    if not literals:
        for place in SOURCES:
            for path in sorted((ROOT.parent / place).rglob("*")):
                if path.is_file() and path.suffix in (".rs", ".py", ".sh", "") and "tests" not in path.parts:
                    literals.append(path.read_text(encoding="utf-8", errors="replace"))
    return any(f'"{word}"' in text or f"'{word}'" in text for text in literals)


def call_body(code, at):
    """The JSON object given to a call by `<<< '...'` at this place; None when none is given, a ValueError when it is no object."""
    m = re.match(r"\s*<<<\s*'([^']*)'", code[at:])
    if not m:
        return None
    body = json.loads(m.group(1))
    if not isinstance(body, dict):
        raise ValueError("not an object")
    return body


schema = json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))
schema_names = names_of(schema, set())
usage_words, usage_flags = ap_usage()
if not usage_words:
    fail("ap_interface_unreadable", "SHA256SUMS", "no help text of `ap` was found")
for name, text in texts.items():
    for number, code in quoted_code(text):
        where = f"{name}:{number}"
        for m in re.finditer(r"(?<![\w./-])ap ([a-z][\w-]*)([^|;&]*)", code):
            verb, rest = m.group(1), m.group(2).split(" -- ")[0]
            if verb not in usage_words:
                fail("unknown_ap_command", where, f"`ap {verb}`: no help text of crates/ap/src has this verb")
                continue
            word = re.match(r"\s+([a-z][a-z-]*)(?=\s|$)", rest)
            if word and word.group(1) not in usage_words[verb]:
                fail("unknown_ap_command", where, f"`ap {verb} {word.group(1)}`: `ap {verb} --help` has no such word")
            for flag in re.findall(r"(?<![\w-])--[a-z][\w-]*", rest):
                if flag != "--help" and flag not in usage_flags[verb]:
                    fail("unknown_ap_flag", where, f"`ap {verb} {flag}`: `ap {verb} --help` does not name it")
        for m in re.finditer(r"\bont (fn|render|action list)(?: ([a-z]\w*))?(?=\s|$)", code):
            kind, called = m.groups()
            try:
                body = call_body(code, m.end())
            except ValueError as error:
                fail("quoted_call_malformed", where, f"`{code}`: {error}")
                continue
            if kind == "action list":
                if called and called not in schema["action_types"]:
                    fail("unknown_ontology_name", where, f"action `{called}`")
                continue
            if kind == "fn":
                table, given = schema["functions"], (body or {}).get("parameters", {})
            else:
                table, called, given = schema["views"], (body or {}).get("view"), (body or {}).get("args", {})
            if not called:
                continue
            if called not in table:
                fail("unknown_ontology_name", where, f"{'function' if kind == 'fn' else 'view'} `{called}`")
                continue
            if kind == "fn":
                declared = table[called].get("parameters") or {}
                required = {p for p, spec in declared.items() if spec.get("required")}
            else:
                declared = required = set(table[called].get("args") or [])
            if required - set(given) or set(given) - set(declared):
                fail("quoted_call_parameters", where, f"`{called}` takes {', '.join(declared) or 'nothing'}, of which it needs {', '.join(sorted(required)) or 'nothing'}; the text gives {', '.join(given) or 'nothing'}")
        if re.fullmatch(r"[a-z][a-z0-9]*(?:_[a-z0-9]+)+", code):
            known = code in schema["functions"] if code.startswith("sql_") else code in schema_names | FOREIGN_NAMES or in_source(code)
            if not known:
                fail("unknown_ontology_name", where, f"`{code}` is no name of ontology/work.schema.json and no literal of the source")

# Paths a reader can open as written: never elided, never into the files of a main checkout (they lag origin/main).
PATHLIKE = re.compile(r"`((?:/|~/|\$[A-Z_]+/|\./|docs/|content/|crates/)[^`\n]*)`")
MAIN_CHECKOUT_FILE = re.compile(r"/(?:root/workspace|home/palantirkc)/platforms/([A-Za-z0-9][\w.-]*)/([A-Za-z0-9._-][^\s`)|,;]*)")
for name, text in texts.items():
    line_of = lambda at: text.count("\n", 0, at) + 1
    for m in PATHLIKE.finditer(text):
        if "\u2026" in m.group(1) or "..." in m.group(1):
            fail("elided_path", f"{name}:{line_of(m.start())}", f"`{m.group(1)}`: write the path in full or as a <pattern>")
    for m in MAIN_CHECKOUT_FILE.finditer(text):
        fail("main_checkout_path", f"{name}:{line_of(m.start())}", f"{m.group(0)}: read it as `git -C /root/workspace/platforms/{m.group(1)} show origin/main:{m.group(2)}`")

# The always-loaded file is plain prose and lists (specs/content/agents-file.md R4).
agents = texts.get("AGENTS.md", "")
for number, line in enumerate(agents.splitlines(), 1):
    if line.startswith("|"):
        fail("agents_table", f"AGENTS.md:{number}", "a table row: the always-loaded file is prose and lists")
# Every absolute path the file names exists, or is a pattern (`<name>` or `*`). The paths are this host's, so this
# runs where the host is (the installed file exists, or the tests name a stand-in) and is skipped in GitHub's CI.
HOST = Path(os.environ.get("CONTENT_CHECK_HOST", INSTALLED + "AGENTS.md"))
ABSOLUTE = re.compile(r"(?<![\w.~:/<>@$-])/[\w.*<>@+-]+(?:/[\w.*<>@+-]*)*")
if HOST.exists():
    for number, line in enumerate(agents.splitlines(), 1):
        for m in ABSOLUTE.finditer(line):
            path = m.group(0).rstrip(".")
            if "<" not in path and "*" not in path and not Path(path).exists():
                fail("agents_path_missing", f"AGENTS.md:{number}", f"{path}: name a path that exists, or write it as a pattern (<name> or *)")
else:
    print(f"agents paths: skipped, {HOST} is absent (not this host)")
    with open(os.environ.get("CHECK_SKIPS") or os.devnull, "a", encoding="utf-8") as skips: skips.write("content-agents-paths\n")

# The design sources: OFFICIAL-DOCS.md names the one route table of the corpus, ROUTE_TABLE at the corpus root, and holds no
# route row of its own. Where the corpus is present (on the host; it is skipped in GitHub's CI) the table exists.
CORPUS = Path(os.environ.get("CONTENT_CHECK_CORPUS", "/root/workspace/external/reference-docs"))
ROUTES = "runtime-references/OFFICIAL-DOCS.md"
ROUTE_TABLE = "ROUTES.md"
if ROUTE_TABLE not in texts.get(ROUTES, ""):
    fail("design_routes_missing", ROUTES, f"it does not name the route table {ROUTE_TABLE} of the corpus")
elif CORPUS.is_dir() and not (CORPUS / ROUTE_TABLE).is_file():
    fail("design_routes_missing", ROUTES, f"{CORPUS / ROUTE_TABLE} does not exist: the file names a missing route table")
for row in texts.get(ROUTES, "").splitlines():
    m = row.startswith("|") and re.search(r"(?<![\w./-])((?:docs|palantir|text)/[^\s`|,;]*)", row)
    if m:
        fail("route_row_outside_routes", ROUTES, f"{m.group(1)}: the routes are in {ROUTE_TABLE} of the corpus")
if not CORPUS.is_dir():
    print(f"corpus routes: skipped, {CORPUS} is absent")
    with open(os.environ.get("CHECK_SKIPS") or os.devnull, "a", encoding="utf-8") as skips: skips.write("content-corpus-routes\n")

# Volatile operational values (specs/content/volatile-facts.md): a value that changes in the world is held once, in the
# store, and instruction text points to the call that reads it. Prose outside fenced code states none of these classes.
WAIVER_FILE = "ci/volatile-facts-waivers.json"
WAIVER_LIMIT, SOURCE_STALE_DAYS = 5, 30
_NUM = r"\d[\d,]*(?:\.\d+)?"
VOLATILE = {
    # A cloud region (or its zone), or the word global beside the word location.
    "location": re.compile(r"\b(?:us|europe|asia|australia|northamerica|southamerica|me|africa)-(?:north|south|east|west|central)(?:east|west)?\d+(?:-[a-z])?\b"
                           r"|\bglobal\b\W+(?:\w+\W+){0,2}?location\b|\blocation\b\W+(?:\w+\W+){0,2}?global\b", re.I),
    # A storage size, a sum of money, or a percent beside remaining, left or free. A count of units or hours is none.
    "amount": re.compile(rf"(?<![\w.]){_NUM}\s?(?:TB|TiB|GB|GiB)\b|\$\s?{_NUM}|(?<![\w.]){_NUM}\s?(?:USD|KRW)\b|\b(?:USD|KRW)\s?{_NUM}"
                         rf"|(?<![\w.]){_NUM}\s?%(?:\s+\w+){{0,2}}\s+(?:remaining|left|free)\b|\b(?:remaining|left|free)(?:\s+\w+){{0,2}}\s+{_NUM}\s?%", re.I),
    # A number beside per, /mo or a month.
    "price": re.compile(rf"(?<![\w.]){_NUM}\s?(?:/\s?mo(?:nth)?\b|per\b|(?:a|each|every) month\b)", re.I),
}
SOURCE_DATE = re.compile(r"source:[^\n]*?\b(\d{4}-\d{2}-\d{2})\b")
INLINE_CODE = re.compile(r"`([^`\n]+)`")
COMMAND_NAME = re.compile(r"(?:[a-z][\w.+-]*|\.{0,2}/[\w./+-]+)(?=\s|$)")


def waiver_fail(detail):
    fail("volatile_waiver_invalid", WAIVER_FILE, detail, where="")


def volatile_hits(text):
    """(line number, class, token, start, end, line, previous line, inside a command's inline code) of every hit outside fenced code."""
    fenced, previous = False, ""
    for number, line in enumerate(text.splitlines(), 1):
        if line.lstrip().startswith(("```", "~~~")):
            fenced = not fenced
        elif not fenced:
            found, last_end = [], 0
            for cls, rx in VOLATILE.items():
                found += [(m.start(), m.end(), cls, m.group(0)) for m in rx.finditer(line)]
            for start, end, cls, token in sorted(found, key=lambda f: (f[0], -f[1])):
                if start < last_end:  # one stretch of text is one hit, not one per class
                    continue
                last_end = end
                in_command = False
                for span in INLINE_CODE.finditer(line):
                    first = COMMAND_NAME.match(span.group(1))
                    if first and span.start(1) + first.end() <= start and end <= span.end(1) and not any(rx.search(first.group(0)) for rx in VOLATILE.values()):
                        in_command = True
                yield number, cls, token, start, end, line, previous, in_command
        previous = line


head_date_cache = []


def head_commit_date():
    """The commit date of HEAD (UTC), or None when git cannot say: the one clock of this check."""
    if not head_date_cache:
        try:
            out = subprocess.run(["git", "-C", str(ROOT.parent), "log", "-1", "--format=%cI", "HEAD"], capture_output=True, text=True, check=True, timeout=60).stdout.strip()
            head_date_cache.append(datetime.fromisoformat(out).astimezone(timezone.utc).date())
        except (OSError, ValueError, subprocess.SubprocessError):
            head_date_cache.append(None)
    return head_date_cache[0]


waivers = []
try:
    waiver_data = json.loads((ROOT.parent / WAIVER_FILE).read_text(encoding="utf-8"))
    if not isinstance(waiver_data, dict) or set(waiver_data) != {"waivers"}:
        raise ValueError("it is one object of the member waivers")
    waivers = waiver_data["waivers"]
    if not isinstance(waivers, list) or not all(isinstance(w, dict) and set(w) == {"file", "token", "reason", "until"} and all(isinstance(v, str) and v for v in w.values()) for w in waivers):
        raise ValueError("waivers is a list of {file, token, reason, until}, each a non-empty string")
except (OSError, ValueError) as error:
    waiver_fail(f"unreadable or malformed ({error})")
    waivers = []
if len(waivers) > WAIVER_LIMIT:
    waiver_fail(f"{len(waivers)} waivers, at most {WAIVER_LIMIT}: correct a value instead of waiving it")
live_waivers = {}
for w in waivers:
    try:
        until = date.fromisoformat(w["until"])
    except ValueError:
        waiver_fail(f"the waiver of '{w['token']}' in {w['file']} has until '{w['until']}', not YYYY-MM-DD")
        continue
    today = head_commit_date()
    if today is None:
        waiver_fail("a waiver is held and the commit date of HEAD is unreadable (git log -1 HEAD)")
        break
    if until < today:
        waiver_fail(f"the waiver of '{w['token']}' in {w['file']} ended {w['until']}, before the commit date of HEAD ({today}): correct the value or renew the waiver with a reason")
    else:
        live_waivers[(w["file"], w["token"])] = False

stands_in = {}  # (class, value) -> {file: (line, token)}: what is stated outside a command's inline code and not waived
volatile_files = dict(texts)  # the owned files and README.md, which a reader loads too
volatile_files["README.md"] = (ROOT / "README.md").read_text(encoding="utf-8") if (ROOT / "README.md").is_file() else ""
for name in sorted(volatile_files):
    for number, cls, token, start, end, line, previous, in_command in volatile_hits(volatile_files[name]):
        if in_command:
            continue
        if (name, token) in live_waivers:
            live_waivers[(name, token)] = True
            continue
        stands_in.setdefault((cls, re.sub(r"[\s,]", "", token).lower()), {}).setdefault(name, (number, token))
        sourced = SOURCE_DATE.search(line) or SOURCE_DATE.search(previous)
        if not sourced:
            fail("volatile_value_in_content", f"{name}:{number}", f"{cls} '{token}': hold it once in the store and point to the call that reads it, or add 'source: YYYY-MM-DD' on this line or the line before")
            continue
        today = head_commit_date()
        if today is None:
            fail("volatile_value_in_content", f"{name}:{number}", f"{cls} '{token}' has a dated source, and the commit date of HEAD is unreadable (git log -1 HEAD)")
        elif (today - date.fromisoformat(sourced.group(1))).days > SOURCE_STALE_DAYS:
            print(f"volatile_source_stale@content/{name}:{number}: {cls} '{token}', source {sourced.group(1)} is {(today - date.fromisoformat(sourced.group(1))).days} days before the commit date of HEAD ({today}); read it again")
for (file, token), used in live_waivers.items():
    if not used:
        waiver_fail(f"the waiver of '{token}' in {file} matches no value there: remove it")
for (cls, value), files in sorted(stands_in.items()):
    if len(files) > 1:
        for name, (number, token) in sorted(files.items()):
            others = ", ".join(f"content/{o}:{files[o][0]}" for o in sorted(files) if o != name)
            fail("volatile_value_twice", f"{name}:{number}", f"{cls} '{token}' also stands in {others}: hold it once in the store")

# Sizes are reported, not limited: a reader of the change sees what grew.
markdown = {str(p.relative_to(ROOT)): p.stat().st_size for p in ROOT.rglob("*.md")}
print(f"content markdown: {sum(markdown.values())} bytes in {len(markdown)} files; " + " ".join(f"{name}={size}" for name, size in sorted(markdown.items())))

for e in errors:
    print(e)
print(f"content check: {len(owned)} files, {len(errors)} errors")
sys.exit(1 if errors else 0)
