"""Tests that ci/gate-files.json stays valid, non-empty, and complete (specs/ap/ci.md R19)."""
import ast
import json
import posixpath
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
GATE_LIST_PATH = "ci/gate-files.json"
GATE_TEST_PATH = "ci/test_gate_files.py"
POLICY_PATH = "host/etc/agent-platform/policy.json"

# Tracked paths named in .github/workflows/**, check, ci/test-shards.json, or a script/test
# they follow that are deliberately left out of ci/gate-files.json (Rust tests, targets
# under test, docs, or unguarded specs).
LEFT_OUT_ON_PURPOSE = {
    "CLAUDE.md": "subject doc read/named by ci/check-content.py and ci/host-run-scope.sh, not a check",
    "README.md": "subject doc named by ci/check-content.py, ci/check-host.py, and shell tests, not a check",
    "content/README.md": "subject doc read by ci/test_check_content.py and ci/test_ci_lists.py, not a check",
    "content/runtime-references/OFFICIAL-DOCS.md": "subject doc checked by ci/check-content.py and ci/test_check_content.py, not a check",
    "content/runtime-references/ONTOLOGY-USE.md": "generated reference doc scanned by ci/check-schema-use.py",
    "content/skills/agy-print/scripts/agy-pick": "skill helper script under test by ci/test_agy_pick.py and ci/test_ap_adhoc_run.py, not a check",
    "content/skills/claude-print/scripts/claude-pick": "skill helper script under test by ci/test_claude_pick.py and ci/test_ap_adhoc_run.py, not a check",
    "content/skills/interview/assets/answers.js": "skill asset under test by ci/test_interview.py, not a check",
    "content/skills/interview/scripts/interview": "skill script under test by ci/test_interview.py, not a check",
    "content/skills/lead/SKILL.md": "subject skill doc read by ci/test_batch_evals.py, ci/test_check_schema_use.py, and ci/test_ci_lists.py, not a check",
    "content/skills/ontology-engineering/SKILL.md": "subject skill doc read by ci/test_batch_design.py and ci/test_skill_ontology.py, not a check",
    "content/skills/ontology-engineering/references/decision-tables.md": "subject skill doc read by ci/test_skill_ontology.py, not a check",
    "crates/ap/README.md": "subject doc whose headings ci/check-content.py checks, not a check",
    "crates/ap/tests/**": (
        "every review of every change already answers 'Which tests does this change remove, skip or loosen?' "
        "(content/skills/lead/scripts/lead-review:345); nearly every change touches them, and a line for each "
        "would make the answers a formality"
    ),
    "docs/designs/drive-ultra-consolidation.md": "design doc referenced by ci/test_ci_lists.py, not a check",
    "docs/runbooks/ap-pg.md": "runbook doc referenced by pg/move tests, not a check",
    "docs/runbooks/recover-host.md": "runbook doc referenced by ci/test_ap_pg.py, not a check",
    "evals/README.md": "eval documentation referenced by eval tests, not a check",
    "evals/batch/design/answer.md": "eval prompt doc under test by ci/test_batch_design.py, not a check",
    "evals/batch/design/build": "eval script under test by ci/test_batch_design.py with scratch copies, not a gate",
    "evals/batch/design/common.py": "eval helper under test by ci/test_batch_design.py, not a gate",
    "evals/batch/evals/README.md": "eval documentation referenced by ci/test_batch_evals.py, not a check",
    "evals/batch/evals/answer.md": "eval prompt doc under test by ci/test_batch_evals.py, not a check",
    "evals/batch/evals/blind.md": "eval prompt doc under test by ci/test_batch_evals.py, not a check",
    "evals/batch/evals/blind.schema.json": "eval schema under test by ci/test_batch_evals.py, not a gate bar",
    "evals/batch/evals/build": "eval script under test by ci/test_batch_evals.py with synthetic repos, not a gate",
    "evals/batch/evals/lead.md": "eval prompt doc under test by ci/test_batch_evals.py, not a check",
    "evals/batch/evals/score": "eval script under test by ci/test_batch_evals.py with synthetic inputs, not a gate",
    "evals/batch/lib.py": "eval helper library under test by ci/test_batch_design.py, not a gate",
    "evals/goal/read": "eval script under test by ci/test_goal_read.py with fake docker/git, not a gate",
    "evals/intake/run": "eval suite runner under test by ci/test_intake_suite.py with fakes (its cases and digests are listed), not a gate",
    "evals/lead/cases.sha256": "eval digest file synthesized/checked in ci/test_batch_evals.py, not a gate bar",
    "evals/lead/run": "eval suite runner under test by ci/test_lead_suite.py and ci/test_batch_evals.py with fakes, not a gate",
    "evals/lead/scoring.md": "eval scoring doc read by ci/test_batch_evals.py, not a check",
    "evals/lesson/replay": "eval script under test by ci/test_lesson_replay.py on synthetic records, not a gate",
    "evals/ontology-design/index.json": "eval case manifest format-checked by ci/test_ontology_design.py and ci/test_batch_design.py, not a gate bar",
    "evals/routing/cases.json": "eval cases referenced with synthetic copies in ci/test_batch_evals.py, not read as a gate bar",
    "evals/routing/run": "eval suite runner under test by ci/test_routing_suite.py, ci/test_intake_suite.py, and ci/test_batch_evals.py with fakes, not a gate",
    "schemas/lifecycle-arch-snapshot-v1.schema.json": "schema under test by tests/test_dashboard_sanitizer.py for scripts/ap-dashboard-feed, not a gate",
    "scripts/ap-academy-backup": "production script under test by scripts/test-backup-store.sh, not a check",
    "scripts/ap-academy-move": "production script under test by ci/test_ap_academy_move.py, not a check",
    "scripts/ap-academy-rehearse": "production script under test by ci/test_ap_academy_rehearse.py, not a check",
    "scripts/ap-archive": "production script under test by scripts/test-ap-archive.sh, not a check",
    "scripts/ap-bypass-audit": "production script under test by ci/test_bypass_audit.py, not a check",
    "scripts/ap-credit-feed": "production script under test by ci/test_credit_feed.py, not a check",
    "scripts/ap-dashboard-feed": "production script under test by tests/test_dashboard_sanitizer.py, not a check",
    "scripts/ap-disk-archive-hook": "production script under test by scripts/test-ap-archive.sh, not a check",
    "scripts/ap-disk-series": "production script under test by ci/test_ops_drill_disk.py, not a check",
    "scripts/ap-drive": "production script under test by ci/test_ap_drive_and_proxy.py, not a check",
    "scripts/ap-google-mcp-proxy": "production script under test by ci/test_ap_drive_and_proxy.py, not a check",
    "scripts/ap-live-copy": "production script under test by ci/test_live_copy.py, not a check",
    "scripts/ap-load-series": "production script under test by ci/test_load_series.py, not a check",
    "scripts/ap-pc-memory": "production script under test by ci/test_pc_memory.py, not a check",
    "scripts/ap-pg": "production script under test by scripts/test-backup-store.sh, not a check",
    "scripts/ap-pupil-terms": "production script under test by ci/test_pupil_terms.py, not a check",
    "scripts/ap-storage-check": "production script under test by ci/test_ap_storage_check.py and tests/test_ap_storage_check.py, not a check",
    "scripts/ap-store-rehearse": "production script under test by ci/test_ap_store_rehearse.py, not a check",
    "scripts/ap_pupil_store.py": "production helper under test by ci/test_pupil_terms.py, not a check",
    "scripts/backup-store.sh": "production script under test by scripts/test-backup-store.sh, not a check",
    "scripts/pc-pull.sh": "production script under test by scripts/test-pc-pull.sh, not a check",
    "scripts/restore-drill.sh": "production script under test by ci/test_ops_drill_disk.py and ci/test_private_database.py, not a check",
    "scripts/test-ap-drive.sh": "helper shell test invoked by ci/test_ap_drive_and_proxy.py for production script, not a gate",
    "scripts/test-ap-google-mcp-proxy.sh": "helper shell test invoked by ci/test_ap_drive_and_proxy.py for production script, not a gate",
    "specs/ap/batch-runners.md": "spec doc cited in scripts/ap-batch-vertex and scripts/ap-credit-feed, not a check",
    "specs/ap/ci.md": "spec doc cited in ci/check-spec-trace.py comments, not in units.approval.guarded",
    "specs/ap/hygiene.md": "spec doc cited in ci/test_tmpfiles_rule.py, not a check",
    "specs/ap/measure.md": "spec doc cited in ci/test_load_series.py, not a check",
    "specs/ap/watch.md": "spec doc cited in ci/test_bypass_audit.py and ci/test_systemd_timers.py, not a check",
    "specs/content/agents-file.md": "spec doc cited in ci/check-content.py comments, not a check",
    "specs/evals/ontology.md": "spec doc cited in ci/test_batch_design.py and ci/test_ontology_design.py, not a check",
    "specs/evals/questions.md": "spec doc cited in ci/test_question_set.py and evals/questions/run, not a check",
}

# Hand-listed gate patterns in lifecycle-platform (absent .gitattributes is omitted).
HAND_PATTERNS = (
    "host/**",
    "crates/ap/src/**",
    "content/skills/lead/scripts/**",
    "REVIEW.md",
    "Cargo.toml",
    ".cargo/**",
    "clippy.toml",
    "rust-toolchain.toml",
)

TOKEN_RE = re.compile(r"[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.*-]+)*")
SHEBANG_RE = re.compile(
    r"^#!\s*(?:/usr/bin/env\s+(?:-\S+\s+)*)?(?:(?:/[A-Za-z0-9_.-]+)*/)?"
    r"(python3?(?:\.[0-9]+)?|bash|sh|dash|ash)(?:\s|$)"
)
CARGO_TEST_FLAG_RE = re.compile(r"--test(?:=|\s+)([A-Za-z0-9_.-]+)")
CARGO_PKG_FLAG_RE = re.compile(r"(?:-p|--package)(?:=|\s+)([A-Za-z0-9_.-]+)")


def is_exact_path(path):
    """Match exact_path() in crates/ap/src/review.rs (R13)."""
    if not path:
        return False
    parts = path.split("/")
    for part in parts:
        if not part or part in (".", ".."):
            return False
        if any(ch in part for ch in "*?["):
            return False
    return True


def is_valid_pattern(pattern):
    """Match write_set_pattern() in crates/ap/src/review.rs (R13)."""
    if not isinstance(pattern, str):
        return False
    raw = pattern.encode("utf-8")
    if not (1 <= len(raw) <= 200):
        return False
    if any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in pattern):
        return False
    if pattern.endswith("/**"):
        return is_exact_path(pattern[:-3])
    return is_exact_path(pattern)


def matches_pattern(pattern, rel_path):
    """Match raw_matches_pattern() in crates/ap/src/review/gate.rs."""
    if pattern.endswith("/**"):
        prefix = pattern[:-2]  # "<dir>/"
        return rel_path.startswith(prefix) and len(rel_path) > len(prefix)
    return rel_path == pattern


def is_left_out(rel_path, left_out):
    """True when rel_path matches any exact path or dir/** pattern in left_out."""
    return any(matches_pattern(pat, rel_path) for pat in left_out)


def pattern_covers(outer, inner):
    """True when every path matched by `inner` is also matched by `outer`."""
    if outer == inner:
        return True
    if outer.endswith("/**"):
        outer_prefix = outer[:-2]
        if inner.endswith("/**"):
            return inner[:-2].startswith(outer_prefix)
        return inner.startswith(outer_prefix) and len(inner) > len(outer_prefix)
    return False


def tracked_files(repo_root):
    out = subprocess.run(
        ["git", "-C", str(repo_root), "-c", "core.quotePath=false", "ls-files", "-z"],
        check=True,
        capture_output=True,
    ).stdout
    return sorted(p.decode("utf-8", "surrogateescape") for p in out.split(b"\0") if p)


def shebang_interpreter(repo_root, rel_path):
    """Return the interpreter name from a file's first line if it starts with #!, else None."""
    if repo_root is None:
        return None
    full = repo_root / rel_path
    if not full.is_file():
        return None
    try:
        with full.open("rb") as fh:
            first = fh.readline(256)
    except OSError:
        return None
    if not first.startswith(b"#!"):
        return None
    line = first.decode("utf-8", errors="ignore").strip()
    m = SHEBANG_RE.match(line)
    return m.group(1) if m else None


def is_followable_script(rel_path, repo_root=None):
    if rel_path == GATE_TEST_PATH:
        return False
    if rel_path == "check" or rel_path.startswith(".github/workflows/"):
        return True
    if rel_path.endswith((".sh", ".py")):
        return True
    return shebang_interpreter(repo_root, rel_path) is not None


def _norm_join(base, *parts):
    if base is None:
        return None
    joined = "/".join([base, *parts]) if base else "/".join(parts)
    norm = posixpath.normpath(joined)
    if norm == "." or norm.startswith("../") or norm == "..":
        return None
    return norm


def extract_python_joined_paths(text, rel_path, tracked_set):
    """Extract repo-relative paths formed by pathlib '/', joinpath, os.path.join, or Path()."""
    try:
        tree = ast.parse(text, filename=rel_path)
    except SyntaxError:
        return set()

    cur_dir = posixpath.dirname(rel_path)
    env = {}

    def eval_path(node):
        if isinstance(node, ast.Name):
            return env.get(node.id)
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            return node.value
        if isinstance(node, ast.Attribute) and node.attr == "parent":
            base = eval_path(node.value)
            if isinstance(base, str):
                if base in ("", "."):
                    return ""
                return posixpath.dirname(base)
        if isinstance(node, ast.Subscript) and isinstance(node.value, ast.Attribute) and node.value.attr == "parents":
            base = eval_path(node.value.value)
            if isinstance(base, str) and isinstance(node.slice, ast.Constant) and isinstance(node.slice.value, int):
                cur = base
                for _ in range(node.slice.value + 1):
                    if cur in ("", "."):
                        return ""
                    cur = posixpath.dirname(cur)
                return cur
        if isinstance(node, ast.Call):
            fn = node.func
            if isinstance(fn, ast.Attribute) and fn.attr == "resolve" and not node.args:
                return eval_path(fn.value)
            if isinstance(fn, ast.Attribute) and fn.attr == "with_name" and len(node.args) == 1:
                base = eval_path(fn.value)
                name = eval_path(node.args[0])
                if isinstance(base, str) and isinstance(name, str):
                    parent = posixpath.dirname(base)
                    return _norm_join(parent, name)
            if isinstance(fn, ast.Attribute) and fn.attr == "joinpath" and node.args:
                base = eval_path(fn.value)
                parts = [eval_path(a) for a in node.args]
                if isinstance(base, str) and all(isinstance(p, str) for p in parts):
                    return _norm_join(base, *parts)
            if isinstance(fn, ast.Attribute) and fn.attr == "join" and node.args:
                parts = [eval_path(a) for a in node.args]
                if all(isinstance(p, str) for p in parts):
                    return _norm_join(parts[0], *parts[1:])
            if isinstance(fn, ast.Attribute) and fn.attr in ("abspath", "realpath") and len(node.args) == 1:
                return eval_path(node.args[0])
            if isinstance(fn, ast.Attribute) and fn.attr == "dirname" and len(node.args) == 1:
                base = eval_path(node.args[0])
                if isinstance(base, str):
                    return "" if base in ("", ".") else posixpath.dirname(base)
            if isinstance(fn, ast.Name) and fn.id in ("Path", "PurePosixPath") and node.args:
                if len(node.args) == 1 and isinstance(node.args[0], ast.Name) and node.args[0].id == "__file__":
                    return rel_path
                parts = [eval_path(a) for a in node.args]
                if all(isinstance(p, str) for p in parts):
                    return _norm_join(parts[0], *parts[1:])
        if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div):
            left = eval_path(node.left)
            right = eval_path(node.right)
            if isinstance(left, str) and isinstance(right, str):
                return _norm_join(left, right)
        return None

    # First pass: collect top-level path variable bindings in file order (repeat once for forward refs).
    for _ in range(2):
        for stmt in tree.body:
            if isinstance(stmt, ast.Assign):
                val = eval_path(stmt.value)
                if isinstance(val, str):
                    for tgt in stmt.targets:
                        if isinstance(tgt, ast.Name):
                            env[tgt.id] = val
            elif isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name) and stmt.value is not None:
                val = eval_path(stmt.value)
                if isinstance(val, str):
                    env[stmt.target.id] = val

    found = set()

    def record_cand(val):
        if not isinstance(val, str) or not val or "\n" in val or len(val) > 200:
            return
        if val in tracked_set and ("/" in val or len(val) > 3):
            found.add(val)
        elif cur_dir:
            joined = posixpath.normpath(f"{cur_dir}/{val}")
            if joined in tracked_set:
                found.add(joined)

    # Bound values themselves may be opened via variable name (e.g. CASES.read_text()).
    for val in env.values():
        record_cand(val)

    for node in ast.walk(tree):
        if isinstance(node, (ast.BinOp, ast.Call)):
            if isinstance(node, ast.BinOp) and not isinstance(node.op, ast.Div):
                continue
            val = eval_path(node)
            if val is not None:
                record_cand(val)
                continue
            # Partial fallback: literal suffix segments inside an unresolved join (e.g. clone / "a" / "b").
            if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div):
                parts = []
                cur = node
                while isinstance(cur, ast.BinOp) and isinstance(cur.op, ast.Div):
                    if isinstance(cur.right, ast.Constant) and isinstance(cur.right.value, str):
                        parts.append(cur.right.value)
                        cur = cur.left
                    else:
                        break
                if parts:
                    parts.reverse()
                    for i in range(len(parts)):
                        cand = _norm_join("", *parts[i:])
                        if cand and "/" in cand:
                            record_cand(cand)
    return found


def collect_rust_tests(repo_root, tracked):
    """Derive tracked Rust integration test files from ci/test-shards.json and --test flags."""
    tracked_set = set(tracked)
    refs = {}  # target -> set of sources

    shards_path = repo_root / "ci" / "test-shards.json"
    if "ci/test-shards.json" in tracked_set and shards_path.is_file():
        data = json.loads(shards_path.read_text(encoding="utf-8"))
        if isinstance(data, dict):
            for names in data.values():
                if not isinstance(names, list):
                    continue
                for name in names:
                    if not isinstance(name, str) or not name:
                        continue
                    cand = f"crates/ap/tests/{name}.rs"
                    if cand in tracked_set:
                        refs.setdefault(cand, set()).add("ci/test-shards.json")

    sources = sorted(p for p in tracked if p.startswith(".github/workflows/"))
    if "check" in tracked_set:
        sources.append("check")

    for src in sources:
        full = repo_root / src
        if not full.is_file():
            continue
        text = full.read_text(encoding="utf-8", errors="replace")
        for line in text.splitlines():
            stripped = line.strip()
            if not stripped or stripped.startswith("#"):
                continue
            test_names = CARGO_TEST_FLAG_RE.findall(stripped)
            if not test_names:
                continue
            pkgs = CARGO_PKG_FLAG_RE.findall(stripped)
            in_engine = bool(re.search(r"\bcd\s+engine\b", stripped))
            for tname in test_names:
                if tname.startswith(("$", "<")):
                    continue
                matched = False
                if pkgs:
                    for pkg in pkgs:
                        order = (
                            (f"engine/crates/{pkg}/tests/{tname}.rs", f"crates/{pkg}/tests/{tname}.rs")
                            if in_engine
                            else (f"crates/{pkg}/tests/{tname}.rs", f"engine/crates/{pkg}/tests/{tname}.rs")
                        )
                        for cand in order:
                            if cand in tracked_set:
                                refs.setdefault(cand, set()).add(src)
                                matched = True
                                break
                if not matched:
                    suffix = f"/tests/{tname}.rs"
                    for p in tracked:
                        if p.endswith(suffix):
                            refs.setdefault(p, set()).add(src)
    return refs


def collect_referenced_paths(repo_root, tracked, left_out=LEFT_OUT_ON_PURPOSE):
    """Collect tracked repo paths started, sourced, or read from .github/workflows/**, check, and tests."""
    tracked_set = set(tracked)
    seeds = sorted(p for p in tracked if p.startswith(".github/workflows/"))
    if "check" in tracked_set:
        seeds.append("check")

    queue = list(seeds)
    visited = set(seeds)
    refs = collect_rust_tests(repo_root, tracked)  # target -> set of referencing files

    def record(target, source):
        refs.setdefault(target, set()).add(source)
        if is_left_out(target, left_out) or target in visited:
            return
        if is_followable_script(target, repo_root):
            visited.add(target)
            queue.append(target)

    # Expand unittest discover loops in check.
    if "check" in tracked_set:
        check_text = (repo_root / "check").read_text(encoding="utf-8", errors="replace")
        if re.search(r"unittest\s+discover\s+-s\s+github\s+-p\s+'test_\*\.py'", check_text):
            for p in tracked:
                if p.startswith("github/test_") and p.endswith(".py"):
                    record(p, "check")
        if re.search(r"unittest\s+discover\s+-s\s+tests\s+-p\s+", check_text):
            for p in tracked:
                if p.startswith("tests/test_") and p.endswith(".py"):
                    record(p, "check")
        if re.search(r"unittest\s+discover\s+-s\s+ci\s+-p\s+", check_text):
            for p in tracked:
                if p.startswith("ci/test_") and p.endswith(".py"):
                    record(p, "check")

    while queue:
        cur = queue.pop(0)
        full = repo_root / cur
        if not full.is_file():
            continue
        text = full.read_text(encoding="utf-8", errors="replace")
        cur_dir = posixpath.dirname(cur)
        for line in text.splitlines():
            stripped = line.strip()
            if not stripped or stripped.startswith("#"):
                continue
            for m in TOKEN_RE.finditer(stripped):
                tok = m.group(0).strip(".,;:'\"()[]{}")
                if not tok:
                    continue
                cand = None
                if tok in tracked_set and ("/" in tok or len(tok) > 3):
                    cand = tok
                elif cur_dir:
                    joined = posixpath.normpath(f"{cur_dir}/{tok}")
                    if joined in tracked_set:
                        cand = joined
                if cand is None and cur == "check":
                    eng = posixpath.normpath(f"engine/{tok}")
                    if eng in tracked_set:
                        cand = eng
                if cand is not None:
                    record(cand, cur)
        is_py = cur.endswith(".py") or (shebang_interpreter(repo_root, cur) or "").startswith("python")
        if is_py:
            for cand in extract_python_joined_paths(text, cur, tracked_set):
                record(cand, cur)
    return refs


def validate_gate_files(repo_root, tracked, gate_data, guarded_patterns, left_out=LEFT_OUT_ON_PURPOSE, require_self=True):
    """Return a list of error strings for ci/gate-files.json against repo_root."""
    errors = []
    if not isinstance(gate_data, dict) or set(gate_data.keys()) != {"paths"}:
        return ["ci/gate-files.json must be a JSON object with only the key 'paths'"]
    patterns = gate_data["paths"]
    if not isinstance(patterns, list) or not patterns:
        return ["ci/gate-files.json 'paths' must be a non-empty array"]

    valid_patterns = []
    for pat in patterns:
        if not is_valid_pattern(pat):
            errors.append(f"invalid pattern: {pat!r}")
        else:
            valid_patterns.append(pat)

    if require_self:
        for required in (GATE_LIST_PATH, GATE_TEST_PATH):
            if required not in valid_patterns:
                errors.append(f"ci/gate-files.json must name {required}")

    for pat in valid_patterns:
        if not any(matches_pattern(pat, t) for t in tracked):
            errors.append(f"pattern matches no tracked file: {pat}")

    refs = collect_referenced_paths(repo_root, tracked, left_out=left_out)
    for target in sorted(refs):
        if is_left_out(target, left_out):
            continue
        if not any(matches_pattern(pat, target) for pat in valid_patterns):
            srcs = ", ".join(sorted(refs[target]))
            errors.append(f"referenced path not covered by any pattern: {target} (from {srcs})")

    for gpat in guarded_patterns:
        if not any(matches_pattern(gpat, t) for t in tracked):
            # Paths of other repositories (e.g. A) or retired paths match nothing in L.
            continue
        if not any(pattern_covers(pat, gpat) for pat in valid_patterns):
            errors.append(f"guarded policy pattern missing from ci/gate-files.json: {gpat}")

    return errors


def load_policy_guarded(repo_root):
    data = json.loads((repo_root / POLICY_PATH).read_text(encoding="utf-8"))
    return data["units"]["approval"]["guarded"]


class GateFilesListTest(unittest.TestCase):
    """ci/gate-files.json matches gate.rs grammar and stays complete (specs/ap/ci.md R19)."""

    # spec: specs/ap/ci.md#R19
    def test_gate_files_list_is_valid_and_whole(self):
        tracked = tracked_files(REPO)
        gate_data = json.loads((REPO / GATE_LIST_PATH).read_text(encoding="utf-8"))
        guarded = load_policy_guarded(REPO)
        errors = validate_gate_files(REPO, tracked, gate_data, guarded)
        self.assertEqual(errors, [], "\n".join(errors))

        # Verify hand-listed patterns present in this repository are covered.
        for pat in HAND_PATTERNS:
            if any(matches_pattern(pat, t) for t in tracked):
                self.assertTrue(
                    any(pattern_covers(gp, pat) for gp in gate_data["paths"]),
                    f"hand-listed pattern missing: {pat}",
                )

        # Every excluded entry must still be a valid pattern matching a tracked file with a non-empty reason.
        for pat, reason in LEFT_OUT_ON_PURPOSE.items():
            self.assertTrue(is_valid_pattern(pat), f"invalid LEFT_OUT_ON_PURPOSE pattern: {pat}")
            self.assertTrue(
                any(matches_pattern(pat, t) for t in tracked),
                f"stale LEFT_OUT_ON_PURPOSE entry: {pat}",
            )
            self.assertTrue(isinstance(reason, str) and reason.strip(), f"empty reason for {pat}")

    # spec: specs/ap/ci.md#R19
    def test_rejects_pattern_without_tracked_file(self):
        # Fails before: no test checked that every pattern in ci/gate-files.json matches a tracked file.
        tracked = [GATE_LIST_PATH, GATE_TEST_PATH, "check", ".github/workflows/rust.yml"]
        gate_data = {
            "paths": [GATE_LIST_PATH, GATE_TEST_PATH, "check", ".github/**", "missing/gone.sh"],
        }
        with tempfile.TemporaryDirectory(prefix="gate-files-empty.") as td:
            root = Path(td)
            (root / ".github" / "workflows").mkdir(parents=True)
            (root / ".github" / "workflows" / "rust.yml").write_text("name: CI\n", encoding="utf-8")
            (root / "check").write_text("#!/bin/sh\necho ok\n", encoding="utf-8")
            errors = validate_gate_files(root, tracked, gate_data, [], left_out={})
        self.assertTrue(any("matches no tracked file: missing/gone.sh" in e for e in errors), errors)

    # spec: specs/ap/ci.md#R19
    def test_rejects_script_named_by_check_that_stands_in_no_pattern(self):
        # Fails before: no test followed scripts named by check/.github/workflows/** against ci/gate-files.json.
        with tempfile.TemporaryDirectory(prefix="gate-files-trial.") as td:
            root = Path(td)
            (root / ".github" / "workflows").mkdir(parents=True)
            (root / "ci").mkdir()
            (root / "scripts").mkdir()
            (root / ".github" / "workflows" / "rust.yml").write_text("name: CI\nrun: ./check\n", encoding="utf-8")
            (root / "check").write_text("#!/bin/sh\nbash scripts/uncovered.sh\n", encoding="utf-8")
            (root / "scripts" / "uncovered.sh").write_text("#!/bin/sh\necho hi\n", encoding="utf-8")
            (root / GATE_LIST_PATH).write_text("{}", encoding="utf-8")
            (root / GATE_TEST_PATH).write_text("", encoding="utf-8")
            tracked = [
                ".github/workflows/rust.yml",
                "check",
                GATE_LIST_PATH,
                GATE_TEST_PATH,
                "scripts/uncovered.sh",
            ]
            gate_data = {"paths": [".github/**", "check", GATE_LIST_PATH, GATE_TEST_PATH]}
            errors = validate_gate_files(root, tracked, gate_data, [], left_out={})
            self.assertTrue(
                any("scripts/uncovered.sh" in e and "not covered" in e for e in errors),
                errors,
            )

            # Follow transitively through a covered script to an uncovered helper.
            (root / "scripts" / "helper.sh").write_text("#!/bin/sh\necho helper\n", encoding="utf-8")
            (root / "scripts" / "uncovered.sh").write_text("#!/bin/sh\nbash scripts/helper.sh\n", encoding="utf-8")
            tracked.append("scripts/helper.sh")
            gate_data["paths"].append("scripts/uncovered.sh")
            errors2 = validate_gate_files(root, tracked, gate_data, [], left_out={})
            self.assertTrue(
                any("scripts/helper.sh" in e and "not covered" in e for e in errors2),
                errors2,
            )

    # spec: specs/ap/ci.md#R19
    def test_rejects_missing_guarded_policy_pattern_and_ignores_absent_other_repo_paths(self):
        # Fails before: no test checked that L-matching units.approval.guarded patterns stand in ci/gate-files.json.
        with tempfile.TemporaryDirectory(prefix="gate-files-guarded.") as td:
            root = Path(td)
            (root / ".github" / "workflows").mkdir(parents=True)
            (root / ".github" / "workflows" / "rust.yml").write_text("name: CI\n", encoding="utf-8")
            (root / "check").write_text("#!/bin/sh\necho ok\n", encoding="utf-8")
            tracked = [
                ".github/workflows/rust.yml",
                "check",
                GATE_LIST_PATH,
                GATE_TEST_PATH,
                "scripts/guarded.sh",
            ]
            gate_data = {"paths": [".github/**", "check", GATE_LIST_PATH, GATE_TEST_PATH]}
            guarded = [
                "scripts/guarded.sh",
                "apps/academy/dc-gang-a/src/lms/examPaperWrite.ts",
            ]
            errors = validate_gate_files(root, tracked, gate_data, guarded, left_out={})
            self.assertTrue(any("guarded policy pattern missing" in e and "scripts/guarded.sh" in e for e in errors), errors)
            self.assertFalse(any("examPaperWrite.ts" in e for e in errors), errors)

            # Adding scripts/guarded.sh satisfies the check while A's absent path stays ignored.
            gate_data["paths"].append("scripts/guarded.sh")
            self.assertEqual(validate_gate_files(root, tracked, gate_data, guarded, left_out={}), [])

    # spec: specs/ap/ci.md#R19
    def test_derives_rust_tests_from_shards_and_test_flags_and_fails_without_exclusion(self):
        with tempfile.TemporaryDirectory(prefix="gate-files-rust.") as td:
            root = Path(td)
            (root / ".github" / "workflows").mkdir(parents=True)
            (root / "ci").mkdir()
            (root / "crates" / "ap" / "tests").mkdir(parents=True)
            (root / "engine" / "crates" / "ont-pg" / "tests").mkdir(parents=True)
            (root / ".github" / "workflows" / "rust.yml").write_text(
                "run: (cd engine && cargo test --locked -p ont-pg --test real_pg)\n",
                encoding="utf-8",
            )
            (root / "check").write_text(
                "#!/bin/sh\ncargo test --locked -p ap --test beta\n",
                encoding="utf-8",
            )
            (root / "ci" / "test-shards.json").write_text(
                json.dumps({"one": ["alpha"], "tail": []}),
                encoding="utf-8",
            )
            for p in (
                "crates/ap/tests/alpha.rs",
                "crates/ap/tests/beta.rs",
                "engine/crates/ont-pg/tests/real_pg.rs",
            ):
                (root / p).write_text("", encoding="utf-8")
            tracked = [
                ".github/workflows/rust.yml",
                "check",
                GATE_LIST_PATH,
                GATE_TEST_PATH,
                "ci/test-shards.json",
                "crates/ap/tests/alpha.rs",
                "crates/ap/tests/beta.rs",
                "engine/crates/ont-pg/tests/real_pg.rs",
            ]
            gate_data = {"paths": [".github/**", "check", GATE_LIST_PATH, GATE_TEST_PATH, "ci/test-shards.json"]}
            errors = validate_gate_files(root, tracked, gate_data, [], left_out={})
            self.assertTrue(any("crates/ap/tests/alpha.rs" in e and "ci/test-shards.json" in e for e in errors), errors)
            self.assertTrue(any("crates/ap/tests/beta.rs" in e and "check" in e for e in errors), errors)
            self.assertTrue(any("engine/crates/ont-pg/tests/real_pg.rs" in e and "rust.yml" in e for e in errors), errors)

            # Excluding crates/ap/tests/** and covering engine/** passes.
            gate_data["paths"].append("engine/**")
            self.assertEqual(
                validate_gate_files(root, tracked, gate_data, [], left_out={"crates/ap/tests/**": "reason"}),
                [],
            )

    # spec: specs/ap/ci.md#R19
    def test_follows_python_tests_joined_paths_and_shebang_programs(self):
        with tempfile.TemporaryDirectory(prefix="gate-files-follow.") as td:
            root = Path(td)
            (root / ".github" / "workflows").mkdir(parents=True)
            (root / "ci").mkdir()
            (root / "evals" / "questions").mkdir(parents=True)
            (root / ".github" / "workflows" / "rust.yml").write_text("run: ./check\n", encoding="utf-8")
            (root / "check").write_text(
                "#!/bin/sh\npython3 -I -B -m unittest discover -s ci -p 'test_*.py'\n",
                encoding="utf-8",
            )
            (root / "ci" / "test_bar.py").write_text(
                "from pathlib import Path\n"
                "ROOT = Path(__file__).resolve().parent.parent\n"
                'RUN = ROOT / "evals" / "questions" / "run"\n'
                'BASE = ROOT / "evals" / "questions" / "baseline.json"\n',
                encoding="utf-8",
            )
            (root / "evals" / "questions" / "run").write_text(
                "#!/usr/bin/env -S python3 -I -B\n"
                "from pathlib import Path\n"
                "HERE = Path(__file__).resolve().parent\n"
                'CASES = HERE / "cases.json"\n',
                encoding="utf-8",
            )
            (root / "evals" / "questions" / "baseline.json").write_text("{}", encoding="utf-8")
            (root / "evals" / "questions" / "cases.json").write_text("[]", encoding="utf-8")
            tracked = [
                ".github/workflows/rust.yml",
                "check",
                GATE_LIST_PATH,
                GATE_TEST_PATH,
                "ci/test_bar.py",
                "evals/questions/run",
                "evals/questions/baseline.json",
                "evals/questions/cases.json",
            ]
            gate_data = {"paths": [".github/**", "check", GATE_LIST_PATH, GATE_TEST_PATH, "ci/**"]}
            errors = validate_gate_files(root, tracked, gate_data, [], left_out={})
            self.assertTrue(any("evals/questions/run" in e and "ci/test_bar.py" in e for e in errors), errors)
            self.assertTrue(any("evals/questions/baseline.json" in e and "ci/test_bar.py" in e for e in errors), errors)
            self.assertTrue(any("evals/questions/cases.json" in e and "evals/questions/run" in e for e in errors), errors)


if __name__ == "__main__":
    unittest.main()
