#!/usr/bin/env python3
"""Source check for content/: the shared instructions every coding CLI loads.

Fails the build when (1) SHA256SUMS (when present) and the files disagree, (2) a SKILL.md lacks its frontmatter block,
(3) a file that content/ routes a reader to does not exist, (4) a path is elided or points into a main checkout's files,
(5) OFFICIAL-DOCS.md does not name the corpus's route table ROUTES.md (or, where the corpus is present, that file is not
at its root), or holds a route row of its own, (6) a file names a retired name (RETIRED_NAMES), (7) a file names the
legacy memory service (RETIRED_MEMORY, without case), (8) AGENTS.md holds a table, or, on the host, names an absolute
path that does not exist, (9) a rule that only the owner may change has left its file (OWNER_RULES), or (10) the text
quotes a verb, a word or a flag that the help of `ap` does not have, a function, a view, an action or a parameter that
ontology/work.schema.json does not have, or a name that neither the schema nor the source holds.
Requirements: specs/content/agents-file.md.
Reads the repository, and the corpus and the host's paths when they are present. Run: python3 -I -B ci/check-content.py
"""
import ast
import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent / "content"
INSTALLED = "/root/.agents/"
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
for name, text in texts.items():
    if name.endswith("/SKILL.md") and not re.match(r"---\n(.*?)\n---", text, re.S):
        fail("skill_without_frontmatter", name, "a SKILL.md starts with a --- name/description --- block")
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
    ("AGENTS.md", "the reviewer is always Opus 5.6 in a fresh run", ("reviewer", "opus 5.6", "fresh run", "did not write", "guarded change", "owner's word")),
    ("AGENTS.md", "the first-class languages", ("rust", "typescript", "python", "first-class")),
    ("AGENTS.md", "write to the user in Korean", ("write to the user in korean",)),
    ("AGENTS.md", "long-term memory is off", ("long-term memory", "off", "no memory tool")),
    ("AGENTS.md", "SSH host keys and the Tailscale boundary stay", ("keep", "ssh host-key", "tailscale boundary")),
    ("AGENTS.md", "the recovery copy is verified before a deletion", ("verify", "recovery copy", "before deleting")),
    ("AGENTS.md", "what only the user can accept", ("only the user", "cannot be undone", "sign in", "pay", "change the goal")),
    ("AGENTS.md", "an approval covers only the act it names", ("an approval covers only", "act", "target", "covers only what can be undone")),
    ("AGENTS.md", "hard-to-undo changes get a reviewed design", ("hard to undo", "policy file", "whole host", "reviewed design")),
    ("AGENTS.md", "counsel of both families before a decision", ("intent", "design", "plan", "deployment", "whole host", "counsel", "`claude-print`", "`agy-print`")),
    ("skills/lead/SKILL.md", "policy and whole-host designs are reviewed", ("reviewed design", "policy file", "whole host")),
    ("skills/lead/SKILL.md", "a counsel does not replace the user's word", ("counsel", "never stands in for the user")),
    ("skills/lead/references/forms.md", "confirmations come as typed messages", ("confirmation", "cannot be undone", "message that the user types", "never through a question dialog")),
    ("skills/ontology-engineering/SKILL.md", "the user accepts a schema version in a typed message", ("schema version", "only after the user accepted", "typed message")),
    ("skills/agy-print/SKILL.md", "a review or design run never skips permission prompts", ("review", "design", "never", "skips permission prompts")),
    ("AGENTS.md", "a stop overrides", ("stop", "overrides")),
    ("skills/lead/SKILL.md", "an approval covers the act it names", ("approval", "only", "act", "target")),
    ("skills/lead/SKILL.md", "what only the user can give", ("never yours", "payment", "cannot be undone", "deletion")),
    ("skills/lead/references/forms.md", "what always blocks a change", ("always block", "loss or exposure of data", "credential", "weakened")),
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
# Programs that live outside this repository (each with its reason).
FOREIGN_PROGRAMS = {
    "ap-yt-transcribe": "external YouTube transcription CLI referenced by google-ultra, not stored in this repository",
}
# Python files in scripts/ and content/**/scripts/ that intentionally take no CLI long flags (each with its reason).
NO_FLAG_PROGRAMS = {
    "interview": "takes only positional subcommands (form, check, page, read), no long flags",
    "ap_pupil_store.py": "shared library module imported by ap-pupil-terms and ap-live-copy, no CLI",
    "test-ap-adhoc-run.py": "test suite for ap-adhoc-run, not a CLI program",
}
FLAG_RX = re.compile(r"^--[a-z][a-z0-9-]*$")
PLACEHOLDER = re.compile(r"[<>*{}]")


def quoted_spans(text):
    """(line number, code, text before inline backtick, fence language or None) for every inline span and fenced line."""
    fence_lang = None
    for number, line in enumerate(text.splitlines(), 1):
        stripped = line.lstrip()
        if stripped.startswith(("```", "~~~")):
            if fence_lang is None:
                info = stripped[3:].strip().split()
                fence_lang = info[0].lower() if info else ""
            else:
                fence_lang = None
        elif fence_lang is not None:
            yield number, line, "", fence_lang
        else:
            for m in re.finditer(r"`([^`]+)`", line):
                yield number, m.group(1), line[:m.start()], None


def ont_interface():
    """Subcommands and options of `ont` read from SPECS, OPTIONS and allows() in engine/crates/ont/src/usage.rs."""
    text = (ROOT.parent / "engine/crates/ont/src/usage.rs").read_text(encoding="utf-8")
    specs_block = re.search(r"const SPECS:\s*&\[Spec\]\s*=\s*&\[(.*?)\n\];", text, re.S)
    opts_block = re.search(r"const OPTIONS:\s*&\[\(&str,\s*&str\)\]\s*=\s*&\[(.*?)\n\];", text, re.S)
    allows_block = re.search(r"fn allows\(command: Command, option: &str\) -> bool \{(.*?)\n\}", text, re.S)
    if not specs_block or not opts_block or not allows_block:
        return {}, set(), set(), False
    all_opts = dict(re.findall(r'\(\s*"([^"]+)"\s*,\s*"([^"]*)"\s*,?\s*\)', opts_block.group(1)))
    if set(re.findall(r'"(--[a-z0-9-]+|-h)"', opts_block.group(1))) - set(all_opts):
        return {}, set(), set(), False
    value_opts = {opt for opt, desc in all_opts.items() if desc}
    no_store_now = set()
    m_excl = re.search(r"if matches!\(\s*command,\s*([^)]+)\)", allows_block.group(1), re.S)
    if m_excl:
        no_store_now = set(re.findall(r"\b[A-Z]\w*", m_excl.group(1)))
    extra_by_cmd = {}
    for cmd_var, opt in re.findall(r'command == ([A-Z]\w*) && option == "([^"]+)"', allows_block.group(1)):
        extra_by_cmd.setdefault(cmd_var, set()).add(opt)
    cmds = {("help",): set(all_opts)}
    for cmd_var, words_raw, opts_raw in re.findall(
        r"command:\s*([A-Z]\w*),\s*words:\s*&\[([^\]]+)\],.*?options:\s*&\[([^\]]*)\]",
        specs_block.group(1),
        re.S,
    ):
        words = tuple(re.findall(r'"([a-z][\w-]*)"', words_raw))
        if not words:
            continue
        allowed = set(re.findall(r'"([^"]+)"', opts_raw))
        allowed.update(("--version", "--help", "-h"))
        if cmd_var not in no_store_now:
            allowed.update(("--store", "--now"))
        allowed.update(extra_by_cmd.get(cmd_var, ()))
        cmds[words] = allowed
    return cmds, set(all_opts), value_opts, True


def parse_ont_tokens(rest, value_opts):
    """Split an `ont` invocation (before `<<<`) into positional words and `--flag` names."""
    tokens = re.findall(r'"[^"]*"|\'[^\']*\'|\S+', rest)
    words, flags = [], []
    i = 0
    while i < len(tokens):
        tok = tokens[i]
        if tok in ("<", ">", ">>", "2>", "2>&1"):
            i += 2 if tok != "2>&1" else 1
            continue
        if tok.startswith("--") and re.match(r"^--[a-z][a-z0-9-]*(?:=|$)", tok):
            flag_name = tok.split("=", 1)[0]
            flags.append(flag_name)
            if "=" not in tok and flag_name in value_opts and i + 1 < len(tokens):
                i += 2
                continue
        elif not tok.startswith("-"):
            words.append(tok)
        i += 1
    return words, flags


def ap_ops():
    """`op` values accepted by `ap intent` and `ap request`, read from their Rust dispatchers."""
    found = {}
    for verb in ("intent", "request"):
        text = (CRATE / "src" / f"{verb}.rs").read_text(encoding="utf-8")
        ops = set()
        for m in re.finditer(r'match r\["op"\]\.as_str\(\)\s*\{([^}]*)\}', text, re.S):
            for arm in re.findall(r"Some\(([^)]+)\)", m.group(1)):
                ops.update(re.findall(r'"([a-z_]+)"', arm))
        if verb == "intent":
            m = re.search(r"fn members\(op: &str.*?\n    Ok\(match op \{(.*?)\n    \}\)", text, re.S)
            if m:
                for line in m.group(1).splitlines():
                    if "=>" in line and not line.lstrip().startswith("Some("):
                        ops.update(re.findall(r'"([a-z_]+)"', line.split("=>", 1)[0]))
        found[verb] = ops
    return found


def spec_ops(verb):
    """`op` names listed in the `## Interface` section of `specs/ap/<verb>.md`."""
    text = (ROOT.parent / "specs/ap" / f"{verb}.md").read_text(encoding="utf-8")
    m = re.search(r"^## Interface\n(.*?)(?=^## |\Z)", text, re.S | re.M)
    if not m:
        return set()
    ops = set()
    for line in m.group(1).splitlines():
        if line.startswith("- "):
            ops.update(re.findall(r"`([a-z_]+)`", line[2:].split(":", 1)[0]))
    return ops


def tracked_files():
    """Paths tracked by Git in this repository (from `git ls-files`)."""
    out = subprocess.run(["git", "-C", str(ROOT.parent), "ls-files", "-z"], capture_output=True, text=True, timeout=60)
    if out.returncode != 0:
        return set()
    return {p for p in out.stdout.split("\0") if p}


def flag_strings(node):
    """CLI `--flag` string constants in a literal or nested list/tuple/set AST node."""
    out = set()
    if isinstance(node, ast.Constant) and isinstance(node.value, str) and FLAG_RX.fullmatch(node.value):
        out.add(node.value)
    elif isinstance(node, (ast.List, ast.Tuple, ast.Set)):
        for elt in node.elts:
            out.update(flag_strings(elt))
    return out


def extract_flags(tree):
    """CLI `--flag` options of a Python program from argparse, or else from flag tables and comparisons."""
    flags = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and node.func.attr == "add_argument":
            flags.update(a.value for a in node.args if isinstance(a, ast.Constant) and isinstance(a.value, str) and a.value.startswith("--"))
        elif isinstance(node, ast.For) and isinstance(node.iter, (ast.List, ast.Tuple)) and any(
            isinstance(n, ast.Call) and isinstance(n.func, ast.Attribute) and n.func.attr == "add_argument" for n in ast.walk(node)
        ):
            for elt in node.iter.elts:
                if isinstance(elt, (ast.List, ast.Tuple)) and elt.elts and isinstance(elt.elts[0], ast.Constant) and isinstance(elt.elts[0].value, str) and elt.elts[0].value.startswith("--"):
                    flags.add(elt.elts[0].value)
    if not flags:
        parsers = [n for n in ast.walk(tree) if isinstance(n, ast.FunctionDef) and n.name in ("parse", "parse_args")]
        if parsers:
            for fn in parsers:
                table = set()
                for sub in ast.walk(fn):
                    if isinstance(sub, ast.Assign) and isinstance(sub.value, ast.Dict) and any(
                        isinstance(t, ast.Name) and t.id in ("known", "opts") for t in sub.targets
                    ):
                        for k, v in zip(sub.value.keys, sub.value.values):
                            if k is not None:
                                table.update(flag_strings(k))
                            table.update(flag_strings(v))
                if table:
                    flags.update(table)
                else:
                    for sub in ast.walk(fn):
                        if isinstance(sub, ast.Compare):
                            for part in [sub.left, *sub.comparators]:
                                flags.update(flag_strings(part))
        else:
            for node in ast.walk(tree):
                if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "_parse_kv_flags":
                    for arg in node.args[1:]:
                        flags.update(flag_strings(arg))
                elif isinstance(node, ast.FunctionDef) and node.name == "main":
                    for sub in ast.walk(node):
                        if isinstance(sub, ast.Compare):
                            for part in [sub.left, *sub.comparators]:
                                flags.update(flag_strings(part))
    flags.discard("--help")
    return flags


def py_flags():
    """Per Python program basename in scripts/ or content/**/scripts/, its CLI `--flag` options."""
    found = {}
    scripts_dir = ROOT.parent / "scripts"
    paths = ([p for p in scripts_dir.iterdir() if p.is_file()] if scripts_dir.is_dir() else []) + list(ROOT.rglob("scripts/*"))
    for path in sorted(paths):
        if not path.is_file() or (path.suffix != ".py" and b"python" not in path.read_bytes()[:40]):
            continue
        rel = path.relative_to(ROOT.parent)
        try:
            tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
        except (SyntaxError, UnicodeDecodeError) as error:
            fail("script_flags_unreadable", "SHA256SUMS", f"{rel}: cannot parse Python source ({error})")
            continue
        flags = extract_flags(tree)
        if flags:
            found[path.name] = flags
        elif path.name not in NO_FLAG_PROGRAMS:
            fail("script_flags_unreadable", "SHA256SUMS", f"{rel}: no CLI long flags found and not listed in NO_FLAG_PROGRAMS")
    return found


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
ont_cmds, ont_all_opts, ont_value_opts, ont_allows_ok = ont_interface()
ont_first = {c[0] for c in ont_cmds}
ap_op_sets = ap_ops()
tracked = tracked_files()
repo_roots = sorted(p.split("/", 1)[0] for p in tracked if "/" in p and p.split("/", 1)[0] != "scripts")
tracked_programs = {Path(p).name for p in tracked if p.startswith("scripts/")}
py_program_flags = py_flags()
py_flag_rx = re.compile(r"(?<![\w./-])(" + "|".join(re.escape(k) for k in sorted(py_program_flags, key=len, reverse=True)) + r")(?![\w.-])([^|;&]*)") if py_program_flags else None
repo_path_rx = re.compile(r"(?<![\w./:-])((?:" + "|".join(re.escape(r) for r in repo_roots) + r")/[A-Za-z0-9_.*<>{}/-]+)") if repo_roots else None
if not usage_words:
    fail("ap_interface_unreadable", "SHA256SUMS", "no help text of `ap` was found")
if len(ont_cmds) <= 1 or not ont_all_opts or not ont_allows_ok:
    fail("ont_interface_unreadable", "SHA256SUMS", "SPECS, OPTIONS or allows() of engine/crates/ont/src/usage.rs was not found or is empty")
if not ap_op_sets["intent"] or not ap_op_sets["request"]:
    fail("ap_interface_unreadable", "SHA256SUMS", "no `op` table of crates/ap/src/{intent,request}.rs was found")
else:
    for verb in ("intent", "request"):
        expected = spec_ops(verb)
        missing = sorted(expected - ap_op_sets[verb])
        if not expected:
            fail("ap_interface_unreadable", "SHA256SUMS", f"no `op` list found in ## Interface of specs/ap/{verb}.md")
        elif missing:
            fail("ap_interface_unreadable", "SHA256SUMS", f"crates/ap/src/{verb}.rs `op` list missed {', '.join(missing)} from specs/ap/{verb}.md Interface")
if not tracked:
    fail("tracked_files_unreadable", "SHA256SUMS", "git ls-files returned no paths")
if not py_program_flags:
    fail("script_flags_unreadable", "SHA256SUMS", "no Python script flags were found in scripts/ or content/**/scripts/")
ROUTES_FILE = "runtime-references/OFFICIAL-DOCS.md"
for name, text in texts.items():
    for number, code, before, fence_lang in quoted_spans(text):
        where = f"{name}:{number}"
        other_repo = fence_lang is None and re.search(r"\bits\s+$", before) is not None
        for m in re.finditer(r"(?<![\w./-])ap ([a-z][\w-]*)([^|;&]*)", code):
            verb, rest = m.group(1), m.group(2).split(" -- ")[0].split("<<<", 1)[0]
            if verb not in usage_words:
                fail("unknown_ap_command", where, f"`ap {verb}`: no help text of crates/ap/src has this verb")
                continue
            word = re.match(r"\s+([a-z][a-z-]*)(?=\s|$)", rest)
            if word and word.group(1) not in usage_words[verb]:
                fail("unknown_ap_command", where, f"`ap {verb} {word.group(1)}`: `ap {verb} --help` has no such word")
            for flag in re.findall(r"(?<![\w-])--[a-z][\w-]*", rest):
                if flag != "--help" and flag not in usage_flags[verb]:
                    fail("unknown_ap_flag", where, f"`ap {verb} {flag}`: `ap {verb} --help` does not name it")
        for m in re.finditer(r"(?<![\w./-])ap (intent|request)(?=\s|$)([^|;&]*)", code):
            verb, rest = m.group(1), m.group(2)
            if "<<<" not in rest:
                continue
            try:
                body = call_body("<<<" + rest.split("<<<", 1)[1], 0)
            except ValueError as error:
                fail("quoted_call_malformed", where, f"`{code}`: {error}")
                continue
            op = body.get("op") if body else None
            if isinstance(op, str) and not PLACEHOLDER.search(op) and op not in ap_op_sets[verb]:
                fail("unknown_ap_op", where, f"`ap {verb}` op `{op}` is not in crates/ap/src/{verb}.rs")
        for m in re.finditer(r"(?<![\w./-])ont(?=\s|$)([^|;&]*)", code):
            rest = m.group(1)
            before_body, has_body, after_body = rest.partition("<<<")
            words, flags = parse_ont_tokens(before_body, ont_value_opts)
            if has_body:
                tail = re.match(r"\s*'[^']*'(.*)", after_body)
                if tail:
                    _, tail_flags = parse_ont_tokens(tail.group(1), ont_value_opts)
                    flags.extend(tail_flags)
            cmd = None
            first = words[0] if words and re.fullmatch(r"[a-z][\w-]*", words[0]) else None
            second = words[1] if len(words) > 1 and re.fullmatch(r"[a-z][\w-]*", words[1]) else None
            if first:
                if first not in ont_first:
                    fail("unknown_ont_command", where, f"`ont {first}`: engine/crates/ont/src/usage.rs has no such subcommand")
                elif second and any(len(c) > 1 and c[0] == first for c in ont_cmds):
                    if (first, second) in ont_cmds:
                        cmd = (first, second)
                    else:
                        fail("unknown_ont_command", where, f"`ont {first} {second}`: engine/crates/ont/src/usage.rs has no such subcommand")
                elif (first,) in ont_cmds:
                    cmd = (first,)
            allowed_opts = ont_cmds[cmd] if cmd in ont_cmds else ont_all_opts
            cmd_label = f"ont {' '.join(cmd)}" if cmd else "ont"
            for flag in flags:
                if flag != "--help" and flag not in allowed_opts:
                    fail("unknown_ont_flag", where, f"`{cmd_label} {flag}`: engine/crates/ont/src/usage.rs does not allow it")
            if not cmd:
                continue
            body = None
            if has_body:
                try:
                    body = call_body("<<<" + after_body, 0)
                except ValueError as error:
                    fail("quoted_call_malformed", where, f"`{code}`: {error}")
                    continue
            if cmd[0] in ("search", "get", "log", "describe"):
                if not body:
                    continue
                for holder in (body, body.get("id"), body.get("object")):
                    if isinstance(holder, dict):
                        ot = holder.get("object_type")
                        if isinstance(ot, str) and not PLACEHOLDER.search(ot) and ot not in schema["object_types"]:
                            fail("unknown_ontology_name", where, f"object_type `{ot}` in `ont {cmd[0]}`")
                if cmd[0] in ("log", "describe"):
                    at = body.get("action_type")
                    if isinstance(at, str) and not PLACEHOLDER.search(at) and at not in schema["action_types"]:
                        fail("unknown_ontology_name", where, f"action_type `{at}` in `ont {cmd[0]}`")
            elif cmd == ("action", "list"):
                called = words[2] if len(words) > 2 else None
                if called and not PLACEHOLDER.search(called) and called not in schema["action_types"]:
                    fail("unknown_ontology_name", where, f"action `{called}`")
            elif cmd in (("fn",), ("render",)):
                if cmd == ("fn",):
                    called = words[1] if len(words) > 1 and re.fullmatch(r"[a-z]\w*", words[1]) else None
                    table, given = schema["functions"], (body or {}).get("parameters", {})
                else:
                    table, called, given = schema["views"], (body or {}).get("view"), (body or {}).get("args", {})
                if not called:
                    continue
                if called not in table:
                    fail("unknown_ontology_name", where, f"{'function' if cmd == ('fn',) else 'view'} `{called}`")
                    continue
                if cmd == ("fn",):
                    declared = table[called].get("parameters") or {}
                    required = {p for p, spec in declared.items() if spec.get("required")}
                else:
                    declared = required = set(table[called].get("args") or [])
                if required - set(given) or set(given) - set(declared):
                    fail("quoted_call_parameters", where, f"`{called}` takes {', '.join(declared) or 'nothing'}, of which it needs {', '.join(sorted(required)) or 'nothing'}; the text gives {', '.join(given) or 'nothing'}")
        if fence_lang != "text" and not other_repo:
            for m in re.finditer(r"(?<![\w./-])(ap-[a-z][\w-]*)(?![\w.-])", code):
                prog = m.group(1)
                if not PLACEHOLDER.search(prog) and prog not in tracked_programs and prog not in FOREIGN_PROGRAMS:
                    fail("unknown_program", where, f"`{prog}` is not in scripts/ or FOREIGN_PROGRAMS")
            for m in re.finditer(r"(?<![\w./:-])(scripts/[A-Za-z0-9_.*<>{}/-]+)", code):
                tok = m.group(1).split(":")[0].rstrip(".,;)")
                if PLACEHOLDER.search(tok) or tok.endswith("/"):
                    continue
                local = f"content/{Path(name).parent}/{tok}"
                if tok not in tracked and local not in tracked and not any(t.startswith(tok + "/") for t in tracked):
                    fail("unknown_program", where, f"`{tok}` is not tracked by Git in this repository")
            if repo_path_rx:
                for m in repo_path_rx.finditer(code):
                    tok = m.group(1).split(":")[0].rstrip(".,;)")
                    if PLACEHOLDER.search(tok) or tok.endswith("/"):
                        continue
                    if tok.startswith("docs/") and (name == ROUTES_FILE or (fence_lang is None and re.search(r"\bCite\s+$", before))):
                        continue
                    if tok not in tracked and not any(t.startswith(tok + "/") for t in tracked):
                        fail("unknown_repo_path", where, f"`{tok}` is not tracked by Git in this repository")
        if py_flag_rx:
            for m in py_flag_rx.finditer(code):
                prog, rest = m.group(1), m.group(2).split(" -- ")[0]
                for flag in re.findall(r"(?<![\w-])--[a-z][\w-]*", rest):
                    if flag != "--help" and flag not in py_program_flags[prog]:
                        fail("unknown_script_flag", where, f"`{prog} {flag}`: {prog} has no such flag")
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

for e in errors:
    print(e)
print(f"content check: {len(owned)} files, {len(errors)} errors")
sys.exit(1 if errors else 0)
