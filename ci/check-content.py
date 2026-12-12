#!/usr/bin/env python3
"""Source check for content/: the shared instructions every coding CLI loads.

Fails the build when (1) SHA256SUMS and the files disagree, (2) always-loaded text
(AGENTS.md, skill frontmatter) carries a value that changes over time, (3) an owned file
names a model (the Lead's page form, which names the reviewers' models, alone excepted), (4) a file that content/ routes a reader to does not exist, (5) a path
is elided or points into a main checkout's files, (6) on a host that has the corpus of
design sources, a line range of OFFICIAL-DOCS.md section 4 falls outside its file, section 4 does not name the corpus's
route table ROUTES.md (or, where the corpus is present, that file is not at its root), or section 4 holds a route row of
its own, (7) a file names a retired name
(RETIRED_NAMES), (8) a file names the legacy memory service (RETIRED_MEMORY, without case), or (9) AGENTS.md
breaks its form (specs/content/agents-file.md): over 4,200 bytes, its eight section headings not in
order, a line over 400 characters or a table row, or, on the host, an absolute path that does not exist, (10) the
Lead skill's execution mode lacks the words of one of its rules (specs/content/lead-skill.md R4), or (11)
ONTOLOGY-USE.md section 2's view and function lists differ from ontology/work.schema.json, (12) prose states a
volatile operational value (a cloud location, an amount, a price) with no dated source and no waiver, one such value
stands in two files, or the total bytes of content/ pass the limit of ci/volatile-facts-waivers.json
(specs/content/volatile-facts.md).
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


listed = {}
for line in (ROOT / "SHA256SUMS").read_text().splitlines():
    digest, name = line.split("  ", 1)
    listed[name] = digest
owned = sorted(str(p.relative_to(ROOT)) for p in ROOT.rglob("*") if p.is_file() and p.name not in ("SHA256SUMS", "README.md"))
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
# The one file that names models: the Lead's page form, whose example page and reviewers name them; the allowed models
# themselves are the policy file's member `models`, not a table here.
MODEL_FILE = "skills/lead/references/unit-page.md"
for name, text in texts.items():
    if name != MODEL_FILE:
        for m in MODEL.finditer(CORPUS_PATH.sub("``", text)):
            fail("model_name_in_content", name, f"'{m.group(0)}' belongs in a task STATE, not in shared instructions")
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
        if "_" in token or token in ("STATE.md", "TASK.md", "STRATEGY.md", "LENS.md", "SKILL.md", "MEMORY.md", "AGENTS.md", "CLAUDE.md", "GEMINI.md", "README.md"):
            continue
        if token not in references:
            fail("route_to_missing_reference", name, f"`{token}` is not in content/runtime-references")

# The files have byte limits, and the core terms of AGENTS.md a count: a term the store describes is answered by `ap status --term`.
CORE_TERM_LIMIT, AGENTS_BYTE_LIMIT, LEAD_SKILL_BYTE_LIMIT, REPORT_SKILL_BYTE_LIMIT = 16, 4200, 5600, 6000
LEAD_REFERENCE_LIMITS = {"interview": 8000, "unit-page": 7000, "judging": 7200, "page-looks": 3800, "owner-word": 6000}
RUNTIME_REFERENCES_TOTAL_BYTE_LIMIT = 48000
core = len(re.findall(r"\*\*[^*]+\*\*", texts.get("AGENTS.md", "").split("## 8. ")[-1]))
if core > CORE_TERM_LIMIT:
    fail("core_terms_over_limit", "AGENTS.md", f"{core} entries, limit {CORE_TERM_LIMIT}: remove one before adding one; `ap status --term` answers a term of the store")
LIMITS = [("AGENTS.md", AGENTS_BYTE_LIMIT), ("skills/lead/SKILL.md", LEAD_SKILL_BYTE_LIMIT), ("skills/report/SKILL.md", REPORT_SKILL_BYTE_LIMIT)]
LIMITS += [(f"skills/lead/references/{n}.md", limit) for n, limit in LEAD_REFERENCE_LIMITS.items()]
# The method of a schema decision of the Ontology engine and its table of the engine's constructs.
LIMITS += [("skills/ontology-engineering/SKILL.md", 4500), ("skills/ontology-engineering/references/engine-map.md", 8000),
           ("skills/ontology-engineering/references/proposal-form.md", 6000)]
for path, limit in LIMITS:
    used = len(texts.get(path, "").encode())
    if used > limit:
        fail("file_over_limit", path, f"{used} bytes, limit {limit}: cut or move text before adding")
rr_used = sum(len(text.encode()) for name, text in texts.items() if name.startswith("runtime-references/"))
if rr_used > RUNTIME_REFERENCES_TOTAL_BYTE_LIMIT:
    fail("file_over_limit", "runtime-references", f"{rr_used} bytes, limit {RUNTIME_REFERENCES_TOTAL_BYTE_LIMIT}: cut or consolidate runtime-references before adding")
# The samples of the report skill pass its own width check: a line over 80 columns, a box off its border, a fence
# never closed or a Markdown table there would be copied into messages by every CLI that reads the sample.
REPORT_SAMPLE = "skills/report/references/board-sample.md"
sample = subprocess.run([sys.executable, "-I", "-B", str(ROOT / "skills/report/scripts/width.py")], input=texts.get(REPORT_SAMPLE, ""),
                        capture_output=True, text=True, timeout=60)
for found in sample.stdout.splitlines() or ([f"width.py exited {sample.returncode}: {sample.stderr.strip()[-200:]}"] if sample.returncode else []):
    fail("report_sample_width", REPORT_SAMPLE, f"{found}: references/terminal-visuals.md")
# The execution mode of the Lead skill (specs/content/lead-skill.md R4): each of its five rules holds its fixed words.
LEAD_EXECUTION_WORDS = ("session of its own", "ap status --wait", "never by a repeated", "subagent", "only the member", "ont render")
execution = re.search(r"^### Execution mode\n(.*?)(?=^#{1,3} |\Z)", texts.get("skills/lead/SKILL.md", ""), re.M | re.S)
missing = [w for w in LEAD_EXECUTION_WORDS if w not in (execution.group(1).lower() if execution else "")]
if missing:
    fail("lead_execution_rule_missing", "skills/lead/SKILL.md", f"`### Execution mode` lacks {', '.join(repr(w) for w in missing)}: specs/content/lead-skill.md R4")

# What content/ says about the command `ap` must exist: a verb in backticks, a section of its README by its heading.
CRATE = ROOT.parent / "crates/ap"
VERB_SOURCES = ("src/main.rs",)  # the dispatch of the command: `arg == "gate"`, `args[0] == "version"`
verbs = set()
for source in VERB_SOURCES:
    for found in re.findall(r'\barg == "([a-z][\w-]*)"|\bargs\[0\] (?:==|!=) "([a-z][\w-]*)"', (CRATE / source).read_text()):
        verbs.update(v for v in found if v)
headings = set(re.findall(r"^## (.+?)\s*$", (CRATE / "README.md").read_text(), re.M))
if not verbs or not headings:
    fail("ap_interface_unreadable", "SHA256SUMS", "no verb of `ap` or no `##` heading of its README was found")
QUOTED = r'"([^"\n]+)"'
QUOTED_LIST = QUOTED + r'(?:(?:,|,? and|,? or) ' + QUOTED + r')*'
SECTION_REFERENCES = (  # `crates/ap/README.md` "A" and "B" | README sections "A" | section "A" of `crates/ap/README.md`
    r"`crates/ap/README\.md`,? (?:sections? )?(" + QUOTED_LIST + ")",
    r"\bREADME,? (?:sections? )?(" + QUOTED_LIST + ")",
    r"\bsections? (" + QUOTED_LIST + r") of `crates/ap/README\.md`",
)
for name, text in texts.items():
    line_of = lambda at: text.count("\n", 0, at) + 1
    for m in re.finditer(r"`ap ([a-z][\w-]*)(?=[\s`])", text):
        if m.group(1) not in verbs:
            fail("unknown_ap_verb", f"{name}:{line_of(m.start())}", f"`ap {m.group(1)}`; the verbs of the command: {', '.join(sorted(verbs))}")
    for rx in SECTION_REFERENCES:
        for m in re.finditer(rx, text):
            for quoted in re.finditer(QUOTED, m.group(1)):
                if quoted.group(1) not in headings:
                    fail("unknown_readme_section", f"{name}:{line_of(m.start(1) + quoted.start())}", f'"{quoted.group(1)}"; the headings of crates/ap/README.md: {", ".join(sorted(headings))}')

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

# The form of the always-loaded file (specs/content/agents-file.md): its eight sections in order, one page of prose.
AGENTS_SECTIONS = ("Who decides", "The order of work", "Four commands", "Evidence", "Effects",
                   "The user's standing limits", "Language", "Where things are")
AGENTS_LINE_LIMIT = 400
agents = texts.get("AGENTS.md", "")
expected = [f"## {n}. {title}" for n, title in enumerate(AGENTS_SECTIONS, 1)]
found = [line.rstrip() for line in agents.splitlines() if line.startswith("## ")]
for heading in expected:
    if heading not in found:
        fail("agents_section_missing", "AGENTS.md", f"'{heading}'")
for heading in found:
    if heading not in expected:
        fail("agents_section_unexpected", "AGENTS.md", f"'{heading}': the file has the eight sections of specs/content/agents-file.md")
if sorted(found) == sorted(expected) and found != expected:
    fail("agents_sections_out_of_order", "AGENTS.md", f"found {' / '.join(found)}")
for number, line in enumerate(agents.splitlines(), 1):
    if len(line) > AGENTS_LINE_LIMIT:
        fail("agents_line_too_long", f"AGENTS.md:{number}", f"{len(line)} characters, limit {AGENTS_LINE_LIMIT}")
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

# The design sources (OFFICIAL-DOCS.md section 4): the section names the one route table of the corpus, ROUTE_TABLE at
# the corpus root, and holds no route row of its own. Where the corpus is present (./check on the host; it is skipped in
# GitHub's CI) the table's file exists, and every line range of a row the section still holds is inside its file.
CORPUS = Path(os.environ.get("CONTENT_CHECK_CORPUS", "/root/workspace/external/reference-docs"))
ROUTES = "runtime-references/OFFICIAL-DOCS.md"
ROUTE_TABLE = "ROUTES.md"
section = texts.get(ROUTES, "").split("\n## 4. ", 1)
body = section[1].split("\n## ", 1)[0] if len(section) == 2 else ""
if len(section) != 2:
    fail("design_routes_section_missing", ROUTES, f"no section '## 4. ' to name the route table {ROUTE_TABLE}")
elif ROUTE_TABLE not in body:
    fail("design_routes_section_missing", ROUTES, f"section 4 does not name the route table {ROUTE_TABLE} of the corpus")
elif CORPUS.is_dir() and not (CORPUS / ROUTE_TABLE).is_file():
    fail("design_routes_section_missing", ROUTES, f"{CORPUS / ROUTE_TABLE} does not exist: section 4 names a missing route table")
# A row of a route table in section 4 is a second table beside ROUTE_TABLE; the routes change only there.
for row in body.splitlines():
    if row.startswith("|"):
        for m in re.finditer(r"(?<![\w./-])((?:docs|palantir|text)/[^\s`|,;]*)", row):
            fail("route_row_outside_routes", ROUTES, f"{m.group(1)}: a route row in section 4; the routes are in {ROUTE_TABLE} of the corpus")
            break
if CORPUS.is_dir() and len(section) == 2:
    checked = 0
    for row in body.splitlines():
        if not row.startswith("| ") or row.startswith(("| Question", "| ---")):
            continue
        current, present = None, False
        for span in re.findall(r"`([^`]*)`", row):
            # A path `docs/<file>.md`, then any number of ranges `:a` or `:a-b` (after the path, or alone after a space,
            # a comma or a semicolon): each range belongs to the newest path of the row.
            for m in re.finditer(r"(?<![\w.-])(docs/[^\s`:,;]+\.md)|(?:(?<=\.md)|(?<![^\s,;(]))(?::(\d+)(?:-(\d+))?)(?!\d)", span):
                if m.group(1):
                    current, present = m.group(1), (CORPUS / m.group(1)).is_file()
                    if not present:
                        fail("design_route_missing_file", ROUTES, current)
                    continue
                if not current:
                    fail("design_route_missing_file", ROUTES, f"{m.group(0)} (a range with no path before it)")
                    continue
                if not present:
                    continue
                first, last = m.group(2), m.group(3) or m.group(2)
                lines = (CORPUS / current).read_text(encoding="utf-8", errors="replace").count("\n") + 1
                checked += 1
                if not (1 <= int(first) <= int(last) <= lines):
                    fail("design_route_out_of_range", ROUTES, f"{current}:{first}-{last} (the file has {lines} lines)")
    print(f"design routes: {checked} line ranges checked against {CORPUS}")
if not CORPUS.is_dir():
    print(f"corpus routes: skipped, {CORPUS} is absent")
    with open(os.environ.get("CHECK_SKIPS") or os.devnull, "a", encoding="utf-8") as skips: skips.write("content-corpus-routes\n")


def ontology_use_schema_lines(schema):
    views = schema.get("views", {})
    zero = [f"`{name}`" for name, view in views.items() if not view.get("args")]
    with_args = [
        f"`{name}` ({', '.join(f'`{arg}`' for arg in view['args'])})"
        for name, view in views.items()
        if view.get("args")
    ]
    functions = schema.get("functions", {})
    prog = [f"`{name}`" for name, fn in functions.items() if fn.get("kind") != "sql"]
    sql = [f"`{name}`" for name, fn in functions.items() if fn.get("kind") == "sql"]
    fn_parts = []
    if prog:
        fn_parts.append(", ".join(prog))
    if sql:
        fn_parts.append("SQL " + ", ".join(sql))
    return [
        f"- Zero-arg views: {', '.join(zero)}.",
        f"- Views with args: {', '.join(with_args)}.",
        f"- Functions (`ont fn <name>`): {'; '.join(fn_parts)}.",
    ]


ONTOLOGY_USE = "runtime-references/ONTOLOGY-USE.md"
SCHEMA_PATH = ROOT.parent / "ontology/work.schema.json"
schema_data = json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))
expected_ou_lines = ontology_use_schema_lines(schema_data)
ou_sec2 = texts.get(ONTOLOGY_USE, "").split("\n## 2. ", 1)
ou_body = ou_sec2[1].split("\n## ", 1)[0] if len(ou_sec2) == 2 else ""
ou_actual = [
    line for line in ou_body.splitlines()
    if line.startswith(("- Zero-arg views:", "- Views with args:", "- Functions (`ont fn <name>`):"))
]
if ou_actual != expected_ou_lines:
    fail(
        "ontology_use_schema_mismatch",
        ONTOLOGY_USE,
        "section 2 view/function lists differ from ontology/work.schema.json",
    )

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


limit_total = None
waivers = []
try:
    waiver_data = json.loads((ROOT.parent / WAIVER_FILE).read_text(encoding="utf-8"))
    if not isinstance(waiver_data, dict) or set(waiver_data) != {"content_bytes_limit", "waivers"}:
        raise ValueError("it is one object of the members content_bytes_limit and waivers")
    limit_total, waivers = waiver_data["content_bytes_limit"], waiver_data["waivers"]
    if isinstance(limit_total, bool) or not isinstance(limit_total, int) or limit_total <= 0:
        raise ValueError("content_bytes_limit is a positive integer")
    if not isinstance(waivers, list) or not all(isinstance(w, dict) and set(w) == {"file", "token", "reason", "until"} and all(isinstance(v, str) and v for v in w.values()) for w in waivers):
        raise ValueError("waivers is a list of {file, token, reason, until}, each a non-empty string")
except (OSError, ValueError) as error:
    waiver_fail(f"unreadable or malformed ({error})")
    limit_total, waivers = None, []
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

content_total = sum(p.stat().st_size for p in ROOT.rglob("*") if p.is_file())
if limit_total is not None and content_total > limit_total:
    fail("content_bytes_over_limit", "", f"{content_total} bytes, limit {limit_total} (content_bytes_limit of {WAIVER_FILE}): cut text before adding; the limit moves only with a reviewed change of that file")

for e in errors:
    print(e)
print(f"content check: {len(owned)} files, {len(errors)} errors")
sys.exit(1 if errors else 0)
