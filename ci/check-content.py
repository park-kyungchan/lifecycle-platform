#!/usr/bin/env python3
"""Source check for content/: the shared instructions every coding CLI loads.

Fails the build when (1) SHA256SUMS (when present) and the files disagree, (2) a SKILL.md lacks its frontmatter block,
(3) a file that content/ routes a reader to does not exist, (4) a path is elided or points into a main checkout's files,
(5) OFFICIAL-DOCS.md does not name the corpus's route table ROUTES.md (or, where the corpus is present, that file is not
at its root), or holds a route row of its own, (6) a file names a retired name (RETIRED_NAMES), (7) a file names the
legacy memory service (RETIRED_MEMORY, without case), (8) AGENTS.md holds a table, or, on the host, names an absolute
path that does not exist, (9) a rule that only the owner may change has left its file (OWNER_RULES), or (10) the text
quotes a verb, a word or a flag that the help of `ap` does not have, a function, a view, an action or a parameter that
ontology/work.schema.json does not have, or a name that neither the schema nor the source holds. It also refuses an
unknown `ap intent`/`request` op (`unknown_ap_op`), unknown `ont` subcommand or flag (`unknown_ont_command`,
`unknown_ont_flag`), unknown `ap-<name>` or `scripts/` program (`unknown_program`), untracked repo path
(`unknown_repo_path`), unknown Python script long flag including per-subcommand flags for `argparse` subparsers
(`unknown_script_flag`), or an unreadable/incomplete interface source (`ap_interface_unreadable`,
`ont_interface_unreadable`, `tracked_files_unreadable`, `script_flags_unreadable`).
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


def parse_commands(code):
    """Read one span into (program, args, body_raw, all_words) tuples; ValueError on unbalanced quotes."""
    def ph_end(at):
        j = at + 1
        while j < n and not code[j].isspace() and code[j] not in ";&()":
            if code[j] == ">": return j + 1 if j > at + 1 else None
            j += 1
        return None
    OPS = (("<<<", "HS"), ("\\|", "SEP"), ("&&", "SEP"), ("||", "SEP"), (">>", "REDIR"), ("2>&1", "REDIR"), ("2>", "REDIR"), ("1>", "REDIR"), ("0<", "REDIR"))
    tokens, i, n = [], 0, len(code)
    while i < n:
        ch = code[i]
        if ch.isspace(): i += 1; continue
        hit = next(((op, k) for op, k in OPS if code.startswith(op, i)), None)
        if hit:
            tokens.append((hit[1], "|" if hit[0] == "\\|" else hit[0], hit[0])); i += len(hit[0])
        elif ch in "|;&()": tokens.append(("SEP", ch, ch)); i += 1
        elif ch == ">" or (ch == "<" and ph_end(i) is None): tokens.append(("REDIR", ch, ch)); i += 1
        else:
            val, start = [], i
            while i < n and not code[i].isspace() and code[i] not in "|;&()>" and code[i:i + 2] != "\\|":
                c = code[i]
                if c == "<":
                    end = ph_end(i)
                    if end is None: break
                    val.append(code[i:end]); i = end
                elif c in "'\"":
                    q, i = c, i + 1
                    while i < n and code[i] != q:
                        if q == '"' and code[i] == "\\" and i + 1 < n and code[i + 1] in '"\\$`': i += 1
                        val.append(code[i]); i += 1
                    if i >= n: raise ValueError(f"unbalanced {q} quote")
                    i += 1
                elif c == "\\" and i + 1 < n: val.append(code[i + 1]); i += 2
                else: val.append(c); i += 1
            tokens.append(("WORD", "".join(val), code[start:i]))
    commands, seg = [], []
    for tok in tokens + [("SEP", ";", ";")]:
        if tok[0] != "SEP": seg.append(tok); continue
        if not seg: continue
        words, all_words, body_raw, j = [], [], None, 0
        while j < len(seg):
            k, v, r = seg[j]
            nxt = seg[j + 1] if j + 1 < len(seg) and seg[j + 1][0] == "WORD" else None
            if k == "HS":
                if body_raw is None: body_raw = (nxt[1], nxt[2]) if nxt else ("", "")
                j += 2 if nxt else 1
            elif k == "REDIR":
                if v != "2>&1" and nxt: all_words.append(nxt[1]); j += 2
                else: j += 1
            else: words.append((v, r)); all_words.append(v); j += 1
        while words and words[0][1] == "$": words.pop(0)
        while words and re.match(r"^[A-Za-z_][A-Za-z0-9_]*=", words[0][1]): words.pop(0)
        commands.append((words[0][0].rsplit("/", 1)[-1] if words else "", [v for v, _ in words[1:]], body_raw, all_words))
        seg = []
    return commands


def split_args(args, value_opts=()):
    """Split args before `--` into (positional words, `--flag` names), skipping values of value_opts."""
    words, flags, i = [], [], 0
    while i < len(args) and args[i] != "--":
        tok = args[i]
        if re.match(r"^--[a-z][a-z0-9-]*(?:=|$)", tok):
            name = tok.split("=", 1)[0]
            flags.append(name)
            i += 2 if ("=" not in tok and name in value_opts and i + 1 < len(args)) else 1
        else:
            if not tok.startswith("-"): words.append(tok)
            i += 1
    return words, flags


def decode_body(body_raw):
    """JSON dict from a quoted here-string (text, raw); None when absent or unquoted; ValueError when invalid."""
    if not body_raw or not body_raw[1] or not (body_raw[1].startswith("'") or (body_raw[1].startswith('"') and "$" not in body_raw[1])):
        return None
    body = json.loads(body_raw[0])
    if not isinstance(body, dict): raise ValueError("not an object")
    return body


def ont_interface():
    """Subcommands and options of `ont` from SPECS, OPTIONS and allows() in engine/crates/ont/src/usage.rs."""
    text = (ROOT.parent / "engine/crates/ont/src/usage.rs").read_text(encoding="utf-8")
    specs = re.search(r"const SPECS:\s*&\[Spec\]\s*=\s*&\[(.*?)\n\];", text, re.S)
    opts = re.search(r"const OPTIONS:\s*&\[\(&str,\s*&str\)\]\s*=\s*&\[(.*?)\n\];", text, re.S)
    allows = re.search(r"fn allows\(command: Command, option: &str\) -> bool \{(.*?)\n\}", text, re.S)
    if not specs or not opts or not allows: return {}, set(), set(), False
    all_opts = dict(re.findall(r'\(\s*"([^"]+)"\s*,\s*"([^"]*)"\s*,?\s*\)', opts.group(1)))
    if set(re.findall(r'"(--[a-z0-9-]+|-h)"', opts.group(1))) - set(all_opts): return {}, set(), set(), False
    m_excl = re.search(r"if matches!\(\s*command,\s*([^)]+)\)", allows.group(1), re.S)
    no_store_now = set(re.findall(r"\b[A-Z]\w*", m_excl.group(1))) if m_excl else set()
    extra = {}
    for var, opt in re.findall(r'command == ([A-Z]\w*) && option == "([^"]+)"', allows.group(1)):
        extra.setdefault(var, set()).add(opt)
    cmds = {("help",): set(all_opts)}
    for var, words_raw, opts_raw in re.findall(r"command:\s*([A-Z]\w*),\s*words:\s*&\[([^\]]+)\],.*?options:\s*&\[([^\]]*)\]", specs.group(1), re.S):
        words = tuple(re.findall(r'"([a-z][\w-]*)"', words_raw))
        if not words: continue
        cmds[words] = set(re.findall(r'"([^"]+)"', opts_raw)) | {"--version", "--help", "-h"} | (set() if var in no_store_now else {"--store", "--now"}) | extra.get(var, set())
    return cmds, set(all_opts), {o for o, d in all_opts.items() if d}, True


def ap_ops():
    """`op` values accepted by `ap intent` and `ap request`, read from their Rust dispatchers."""
    found = {}
    for verb in ("intent", "request"):
        text = (CRATE / "src" / f"{verb}.rs").read_text(encoding="utf-8")
        ops = {op for m in re.finditer(r'match r\["op"\]\.as_str\(\)\s*\{([^}]*)\}', text, re.S) for arm in re.findall(r"Some\(([^)]+)\)", m.group(1)) for op in re.findall(r'"([a-z_]+)"', arm)}
        if verb == "intent" and (m := re.search(r"fn members\(op: &str.*?\n    Ok\(match op \{(.*?)\n    \}\)", text, re.S)):
            ops.update(op for line in m.group(1).splitlines() if "=>" in line and not line.lstrip().startswith("Some(") for op in re.findall(r'"([a-z_]+)"', line.split("=>", 1)[0]))
        found[verb] = ops
    return found


def spec_ops(verb):
    """`op` names listed in the `## Interface` section of `specs/ap/<verb>.md`."""
    m = re.search(r"^## Interface\n(.*?)(?=^## |\Z)", (ROOT.parent / "specs/ap" / f"{verb}.md").read_text(encoding="utf-8"), re.S | re.M)
    return {op for line in m.group(1).splitlines() if line.startswith("- ") for op in re.findall(r"`([a-z_]+)`", line[2:].split(":", 1)[0])} if m else set()


def tracked_files():
    """Paths tracked by Git in this repository (from `git ls-files`)."""
    out = subprocess.run(["git", "-C", str(ROOT.parent), "ls-files", "-z"], capture_output=True, text=True, timeout=60)
    return {p for p in out.stdout.split("\0") if p} if out.returncode == 0 else set()


def flag_strings(node):
    """CLI `--flag` string constants in a literal or nested list/tuple/set AST node."""
    if isinstance(node, ast.Constant) and isinstance(node.value, str) and FLAG_RX.fullmatch(node.value): return {node.value}
    return {f for e in node.elts for f in flag_strings(e)} if isinstance(node, (ast.List, ast.Tuple, ast.Set)) else set()


def _assign_call(node):
    if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name) and isinstance(node.value, ast.Call):
        fn = node.value.func
        attr = fn.attr if isinstance(fn, ast.Attribute) else (fn.id if isinstance(fn, ast.Name) else None)
        recv = fn.value.id if isinstance(fn, ast.Attribute) and isinstance(fn.value, ast.Name) else None
        return node.targets[0].id, attr, recv, node.value
    return None


def extract_flags(tree):
    """CLI `--flag` options of a Python program, per subcommand for named argparse `add_parser` calls.

    Returns (all_flags, sub_info) where sub_info is (global_flags, sub_flags, value_flags) or None.
    """
    assigns = [a for n in ast.walk(tree) if (a := _assign_call(n))]
    parser_vars = {t for t, attr, _, _ in assigns if attr == "ArgumentParser"}
    sub_vars = {t for t, attr, recv, _ in assigns if attr == "add_subparsers" and recv in parser_vars}
    subparser_cmd = {
        t: c.args[0].value for t, attr, recv, c in assigns
        if attr == "add_parser" and recv in sub_vars and c.args and isinstance(c.args[0], ast.Constant) and isinstance(c.args[0].value, str)
    }
    flags, global_flags, value_flags = set(), set(), set()
    sub_flags = {cmd: set() for cmd in subparser_cmd.values()}
    add = lambda recv, fs, is_val=False: (
        flags.update(fs),
        subparser_cmd and (value_flags.update(fs) if is_val else None),
        subparser_cmd and (sub_flags[subparser_cmd[recv]] if recv in subparser_cmd else global_flags).update(fs),
    )
    for node in ast.walk(tree):
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and node.func.attr == "add_argument":
            is_val = not any(kw.arg == "action" and isinstance(kw.value, ast.Constant) and kw.value.value in ("store_true", "store_false", "store_const", "count", "help", "version") for kw in node.keywords)
            add(node.func.value.id if isinstance(node.func.value, ast.Name) else None, {a.value for a in node.args if isinstance(a, ast.Constant) and isinstance(a.value, str) and a.value.startswith("--")}, is_val)
        elif isinstance(node, ast.For) and isinstance(node.iter, (ast.List, ast.Tuple)):
            calls = [n for n in ast.walk(node) if isinstance(n, ast.Call) and isinstance(n.func, ast.Attribute) and n.func.attr == "add_argument"]
            if calls:
                fs = {e.elts[0].value for e in node.iter.elts if isinstance(e, (ast.List, ast.Tuple)) and e.elts and isinstance(e.elts[0], ast.Constant) and isinstance(e.elts[0].value, str) and e.elts[0].value.startswith("--")}
                add(calls[0].func.value.id if isinstance(calls[0].func.value, ast.Name) else None, fs)
    if not flags:
        parsers = [n for n in ast.walk(tree) if isinstance(n, ast.FunctionDef) and n.name in ("parse", "parse_args")]
        for fn in parsers:
            table = set()
            for sub in ast.walk(fn):
                if isinstance(sub, ast.Assign) and isinstance(sub.value, ast.Dict) and any(isinstance(t, ast.Name) and t.id in ("known", "opts") for t in sub.targets):
                    for k, v in zip(sub.value.keys, sub.value.values):
                        table.update((flag_strings(k) if k is not None else set()) | flag_strings(v))
            flags.update(table or {f for sub in ast.walk(fn) if isinstance(sub, ast.Compare) for p in (sub.left, *sub.comparators) for f in flag_strings(p)})
        if not parsers:
            for n in ast.walk(tree):
                if isinstance(n, ast.Call) and isinstance(n.func, ast.Name) and n.func.id == "_parse_kv_flags":
                    flags.update(*(flag_strings(a) for a in n.args[1:]))
                elif isinstance(n, ast.FunctionDef) and n.name == "main":
                    flags.update(f for sub in ast.walk(n) if isinstance(sub, ast.Compare) for p in (sub.left, *sub.comparators) for f in flag_strings(p))
    flags.discard("--help"); global_flags.discard("--help")
    for s in sub_flags.values(): s.discard("--help")
    return flags, ((global_flags, sub_flags, value_flags) if subparser_cmd else None)


def py_flags():
    """Per Python program basename in scripts/ or content/**/scripts/, (all_flags, sub_info)."""
    found, scripts_dir = {}, ROOT.parent / "scripts"
    for path in sorted(([p for p in scripts_dir.iterdir() if p.is_file()] if scripts_dir.is_dir() else []) + list(ROOT.rglob("scripts/*"))):
        if not path.is_file() or (path.suffix != ".py" and b"python" not in path.read_bytes()[:40]): continue
        rel = path.relative_to(ROOT.parent)
        try: flags, sub_info = extract_flags(ast.parse(path.read_text(encoding="utf-8"), filename=str(path)))
        except (SyntaxError, UnicodeDecodeError) as error:
            fail("script_flags_unreadable", "SHA256SUMS", f"{rel}: cannot parse Python source ({error})"); continue
        if flags: found[path.name] = (flags, sub_info)
        elif path.name not in NO_FLAG_PROGRAMS:
            fail("script_flags_unreadable", "SHA256SUMS", f"{rel}: no CLI long flags found and not listed in NO_FLAG_PROGRAMS")
    return found


def ap_usage():
    """Per verb of `ap`, (usage words, long flags, pure value flags) read from the crate's help text."""
    words, flags, val, nonval = {}, {}, {}, {}
    for path in sorted((CRATE / "src").rglob("*.rs")):
        for literal in re.findall(r'"(Usage: ap (?:[^"\\]|\\.)*)"', path.read_text(encoding="utf-8"), re.S):
            literal = literal.replace("\\n", "\n")
            for line in literal.splitlines():
                m = re.match(r"(?:Usage:| {6}) ap ([a-z][\w-]*)(.*)", line)
                if not m: break
                verb, rest = m.group(1), m.group(2)
                words.setdefault(verb, set()).update(re.findall(r"(?<![\w-])[a-z][\w-]*", re.sub(r"<[^|>]*>|< request\.json", " ", rest)))
                flags.setdefault(verb, set()).update(re.findall(r"(?<![\w-])--[a-z][\w-]*", literal))
                for fm in re.finditer(r"(--[a-z][\w-]*)(?:\s+(<|\S+))?", rest):
                    (val if fm.group(2) == "<" else nonval).setdefault(verb, set()).add(fm.group(1))
    return words, flags, {v: val[v] - nonval.get(v, set()) for v in val}


def names_of(node, found):
    """Every key and every one-word string of the schema."""
    if isinstance(node, dict):
        for k, v in node.items(): found.add(k); names_of(v, found)
    elif isinstance(node, list):
        for v in node: names_of(v, found)
    elif isinstance(node, str) and re.fullmatch(r"\w+", node): found.add(node)
    return found


literals = []


def in_source(word):
    """Whether the source holds the word as a literal of its own."""
    if not literals:
        for place in SOURCES:
            for path in sorted((ROOT.parent / place).rglob("*")):
                if path.is_file() and path.suffix in (".rs", ".py", ".sh", "") and "tests" not in path.parts:
                    literals.append(path.read_text(encoding="utf-8", errors="replace"))
    return any(f'"{word}"' in text or f"'{word}'" in text for text in literals)


def check_ont_call(cmd, words, body_raw, code, where):
    if not cmd: return
    try: body = decode_body(body_raw)
    except ValueError as error: return fail("quoted_call_malformed", where, f"`{code}`: {error}")
    if cmd[0] in ("search", "get", "log", "describe") and body:
        for h in (body, body.get("id"), body.get("object")):
            if isinstance(h, dict) and isinstance(ot := h.get("object_type"), str) and not PLACEHOLDER.search(ot) and ot not in schema["object_types"]:
                fail("unknown_ontology_name", where, f"object_type `{ot}` in `ont {cmd[0]}`")
        if cmd[0] in ("log", "describe") and isinstance(at := body.get("action_type"), str) and not PLACEHOLDER.search(at) and at not in schema["action_types"]:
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
        if not called: return
        if called not in table:
            return fail("unknown_ontology_name", where, f"{'function' if cmd == ('fn',) else 'view'} `{called}`")
        declared = (table[called].get("parameters") or {}) if cmd == ("fn",) else set(table[called].get("args") or [])
        required = {p for p, spec in declared.items() if spec.get("required")} if cmd == ("fn",) else declared
        if required - set(given) or set(given) - set(declared):
            fail("quoted_call_parameters", where, f"`{called}` takes {', '.join(declared) or 'nothing'}, of which it needs {', '.join(sorted(required)) or 'nothing'}; the text gives {', '.join(given) or 'nothing'}")


def check_base_fallback(code, where):
    """Exact origin/main check for a quoted span that parse_commands cannot read (e.g. unbalanced quotes)."""
    for m in re.finditer(r"(?<![\w./-])ap ([a-z][\w-]*)([^|;&]*)", code):
        verb, rest = m.group(1), m.group(2).split(" -- ")[0]
        if verb not in usage_words: fail("unknown_ap_command", where, f"`ap {verb}`: no help text of crates/ap/src has this verb"); continue
        word = re.match(r"\s+([a-z][a-z-]*)(?=\s|$)", rest)
        if word and word.group(1) not in usage_words[verb]: fail("unknown_ap_command", where, f"`ap {verb} {word.group(1)}`: `ap {verb} --help` has no such word")
        for flag in re.findall(r"(?<![\w-])--[a-z][\w-]*", rest):
            if flag != "--help" and flag not in usage_flags[verb]: fail("unknown_ap_flag", where, f"`ap {verb} {flag}`: `ap {verb} --help` does not name it")
    for m in re.finditer(r"\bont (fn|render|action list)(?: ([a-z]\w*))?(?=\s|$)", code):
        kind, called = m.groups()
        mc = re.match(r"\s*<<<\s*'([^']*)'", code[m.end():])
        cmd = ("action", "list") if kind == "action list" else (kind,)
        check_ont_call(cmd, list(cmd) + ([called] if called else []), (mc.group(1), f"'{mc.group(1)}'") if mc else None, code, where)


schema = json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))
schema_names = names_of(schema, set())
usage_words, usage_flags, ap_value_flags = ap_usage()
ap_all_value_flags = set().union(*ap_value_flags.values()) if ap_value_flags else set()
ont_cmds, ont_all_opts, ont_value_opts, ont_allows_ok = ont_interface()
ont_first = {c[0] for c in ont_cmds}
ap_op_sets = ap_ops()
tracked = tracked_files()
repo_roots = {p.split("/", 1)[0] for p in tracked if "/" in p and p.split("/", 1)[0] != "scripts"}
tracked_programs = {Path(p).name for p in tracked if p.startswith("scripts/")}
py_program_flags = py_flags()
if not usage_words: fail("ap_interface_unreadable", "SHA256SUMS", "no help text of `ap` was found")
if len(ont_cmds) <= 1 or not ont_all_opts or not ont_allows_ok:
    fail("ont_interface_unreadable", "SHA256SUMS", "SPECS, OPTIONS or allows() of engine/crates/ont/src/usage.rs was not found or is empty")
if not ap_op_sets["intent"] or not ap_op_sets["request"]:
    fail("ap_interface_unreadable", "SHA256SUMS", "no `op` table of crates/ap/src/{intent,request}.rs was found")
else:
    for verb in ("intent", "request"):
        expected = spec_ops(verb)
        missing = sorted(expected - ap_op_sets[verb])
        if not expected: fail("ap_interface_unreadable", "SHA256SUMS", f"no `op` list found in ## Interface of specs/ap/{verb}.md")
        elif missing: fail("ap_interface_unreadable", "SHA256SUMS", f"crates/ap/src/{verb}.rs `op` list missed {', '.join(missing)} from specs/ap/{verb}.md Interface")
if not tracked: fail("tracked_files_unreadable", "SHA256SUMS", "git ls-files returned no paths")
if not py_program_flags: fail("script_flags_unreadable", "SHA256SUMS", "no Python script flags were found in scripts/ or content/**/scripts/")
ROUTES_FILE = "runtime-references/OFFICIAL-DOCS.md"
for name, text in texts.items():
    for number, code, before, fence_lang in quoted_spans(text):
        where = f"{name}:{number}"
        other_repo = fence_lang is None and re.search(r"\bits\s+$", before) is not None
        try: commands = parse_commands(code)
        except ValueError: check_base_fallback(code, where); commands = ()
        for prog, args, body_raw, all_words in commands:
            if prog == "ap":
                words, flags = split_args(args, ap_all_value_flags)
                verb = words[0] if words and re.fullmatch(r"[a-z][\w-]*", words[0]) else None
                if verb and verb not in usage_words:
                    fail("unknown_ap_command", where, f"`ap {verb}`: no help text of crates/ap/src has this verb")
                elif verb:
                    words, flags = split_args(args, ap_value_flags.get(verb, set()))
                    sub = words[1] if len(words) > 1 and re.fullmatch(r"[a-z][a-z-]*", words[1]) else None
                    if sub and sub not in usage_words[verb]: fail("unknown_ap_command", where, f"`ap {verb} {sub}`: `ap {verb} --help` has no such word")
                    for flag in flags:
                        if flag != "--help" and flag not in usage_flags[verb]: fail("unknown_ap_flag", where, f"`ap {verb} {flag}`: `ap {verb} --help` does not name it")
                    if verb in ("intent", "request") and body_raw is not None:
                        try: body = decode_body(body_raw)
                        except ValueError as error: fail("quoted_call_malformed", where, f"`{code}`: {error}")
                        else:
                            op = body.get("op") if body else None
                            if isinstance(op, str) and not PLACEHOLDER.search(op) and op not in ap_op_sets[verb]:
                                fail("unknown_ap_op", where, f"`ap {verb}` op `{op}` is not in crates/ap/src/{verb}.rs")
            elif prog == "ont":
                words, flags = split_args(args, ont_value_opts)
                first = words[0] if words and re.fullmatch(r"[a-z][\w-]*", words[0]) else None
                second = words[1] if len(words) > 1 and re.fullmatch(r"[a-z][\w-]*", words[1]) else None
                cmd = None
                if first and first not in ont_first: fail("unknown_ont_command", where, f"`ont {first}`: engine/crates/ont/src/usage.rs has no such subcommand")
                elif first and second and any(len(c) > 1 and c[0] == first for c in ont_cmds):
                    if (first, second) in ont_cmds: cmd = (first, second)
                    else: fail("unknown_ont_command", where, f"`ont {first} {second}`: engine/crates/ont/src/usage.rs has no such subcommand")
                elif first and (first,) in ont_cmds: cmd = (first,)
                allowed = ont_cmds[cmd] if cmd in ont_cmds else ont_all_opts
                for flag in flags:
                    if flag != "--help" and flag not in allowed: fail("unknown_ont_flag", where, f"`ont {' '.join(cmd) if cmd else ''}{' ' if cmd else ''}{flag}`: engine/crates/ont/src/usage.rs does not allow it")
                check_ont_call(cmd, words, body_raw, code, where)
            py_prog, py_args = (prog, args) if prog in py_program_flags else (None, ())
            if not py_prog and prog in ("python", "python3"):
                for idx, tok in enumerate(args):
                    if tok == "--": break
                    if not tok.startswith("-"):
                        if (base := tok.rsplit("/", 1)[-1]) in py_program_flags: py_prog, py_args = base, args[idx + 1:]
                        break
            if py_prog:
                all_flags, sub_info = py_program_flags[py_prog]
                words, flags = split_args(py_args, sub_info[2] if sub_info else ())
                allowed = (sub_info[0] | sub_info[1][words[0]]) if sub_info and words and words[0] in sub_info[1] else all_flags
                for flag in flags:
                    if flag != "--help" and flag not in allowed: fail("unknown_script_flag", where, f"`{py_prog} {flag}`: {py_prog} has no such flag")
            if fence_lang != "text" and not other_repo:
                for tok in all_words:
                    clean = tok.rstrip(".,;:)")
                    if re.fullmatch(r"ap-[a-z][\w-]*", clean) and clean not in tracked_programs and clean not in FOREIGN_PROGRAMS:
                        fail("unknown_program", where, f"`{clean}` is not in scripts/ or FOREIGN_PROGRAMS")
                    path = clean.split(":", 1)[0].rstrip(".,;)")
                    if PLACEHOLDER.search(path) or path.endswith("/"): continue
                    if path.startswith("scripts/"):
                        if path not in tracked and f"content/{Path(name).parent}/{path}" not in tracked and not any(t.startswith(path + "/") for t in tracked):
                            fail("unknown_program", where, f"`{path}` is not tracked by Git in this repository")
                    elif "/" in path and path.split("/", 1)[0] in repo_roots:
                        if path.startswith("docs/") and (name == ROUTES_FILE or (fence_lang is None and re.search(r"\bCite\s+$", before))): continue
                        if path not in tracked and not any(t.startswith(path + "/") for t in tracked):
                            fail("unknown_repo_path", where, f"`{path}` is not tracked by Git in this repository")
        if re.fullmatch(r"[a-z][a-z0-9]*(?:_[a-z0-9]+)+", code):
            if not (code in schema["functions"] if code.startswith("sql_") else code in schema_names | FOREIGN_NAMES or in_source(code)):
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
