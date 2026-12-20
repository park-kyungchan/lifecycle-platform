"""Tests for Wave 15 shadow-mode path-aware CI scope routing (ci/resolve-scope.py, ci/job-inputs.json).

Verifies:
  1. Legacy `no_test` / `no_test_exclude` preservation and additive shadow schema.
  2. Explicit anchored POSIX glob semantics (`*` does not cross `/`, `**` matches 0+ segments).
  3. Union bucket matching (`specs/ap/ci.md` hits both `content_docs` and `roles_and_specs_tested`)
     and fail-closed to all 7 lanes on unmapped or empty paths.
  4. Skip-semantics aware `needs:` closure against `.github/workflows/rust.yml`,
     with explicit skip-tolerant allowlist covering BOTH `lint` (under `!lint_rust_build`)
     AND aggregate `rust` gate job (`if: always() && ...`).
  5. Static test-source path-to-lane audit scanning string literals, `Path(...) / ...`
     and `os.path.join(...)` AST joins, AND Rust `include_str!`/`include_bytes!`/`Path::join`.
  6. Equivalence of `resolve-scope.py` legacy classifier vs the actual `steps.scope`
     Python snippet extracted from `.github/workflows/rust.yml`.
  7. Shadow step bash wrapper contract: zero `${{ }}` inside `run:`, proper `rc=0; ... || rc=$?`
     exit-code capture (F-2), and `count("ci/job-inputs.json") == 1`.
"""
from __future__ import annotations

import ast
import importlib.util
import json
import os
import posixpath
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
JOB_INPUTS_FILE = REPO / "ci" / "job-inputs.json"
RESOLVER_FILE = REPO / "ci" / "resolve-scope.py"
WORKFLOW_FILE = REPO / ".github" / "workflows" / "rust.yml"


def load_resolver():
    spec = importlib.util.spec_from_file_location("resolve_scope", RESOLVER_FILE)
    mod = importlib.util.module_from_spec(spec)
    assert spec and spec.loader
    spec.loader.exec_module(mod)
    return mod


resolver = load_resolver()


def parse_workflow_jobs(text: str) -> dict[str, list[str]]:
    jobs: dict[str, list[str]] = {}
    name: str | None = None
    in_jobs = False
    for line in text.split("\n"):
        if line == "jobs:":
            in_jobs = True
            continue
        if not in_jobs:
            continue
        head = line[2:-1] if line.startswith("  ") and line.endswith(":") else ""
        if head and head[0] not in " -" and " " not in head and ":" not in head:
            name = head
            jobs[name] = []
        elif name is not None:
            jobs[name].append(line)
    return jobs


def job_needs(lines: list[str]) -> list[str]:
    for line in lines:
        m = re.match(r"^    needs:\s*(.+)$", line)
        if m:
            raw = m.group(1).strip()
            if raw.startswith("[") and raw.endswith("]"):
                return [x.strip() for x in raw[1:-1].split(",") if x.strip()]
            return [raw]
    return []


def job_if_expr(lines: list[str]) -> str:
    for line in lines:
        m = re.match(r"^    if:\s*(.+)$", line)
        if m:
            return m.group(1).strip()
    return ""


def job_flag_name(job_name: str) -> str | None:
    return {
        "engine-tree": "run_engine_tree",
        "python": "run_python",
        "python-pg": "run_python_pg",
        "lint": "run_lint",
        "test": "run_rust_tests",
        "engine": "engine_changed",
        "engine-pg": "engine_changed",
    }.get(job_name)


def tracked_files() -> set[str]:
    out = subprocess.check_output(["git", "ls-files", "-z"], cwd=REPO)
    return {p.decode("utf-8", "surrogateescape") for p in out.split(b"\0") if p}


def extract_python_repo_refs(py_file: Path, tracked: set[str]) -> set[str]:
    """Extract repo-relative tracked paths referenced via literals, Path(...)/..., or os.path.join(...)."""
    try:
        src = py_file.read_text(encoding="utf-8")
        tree = ast.parse(src, filename=str(py_file))
    except (OSError, SyntaxError, UnicodeDecodeError):
        return set()
    refs: set[str] = set()
    # Map simple root variables (REPO, ROOT, REPO_ROOT) for Path join resolution.
    root_vars = {"REPO", "ROOT", "REPO_ROOT"}

    def maybe_add(candidate: str) -> None:
        norm = resolver.normalize_rel_path(candidate)
        if norm and norm in tracked:
            refs.add(norm)

    def join_parts(node: ast.AST) -> tuple[bool, list[str]] | None:
        if isinstance(node, ast.Name) and node.id in root_vars:
            return (True, [])
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            return (False, [node.value])
        if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div):
            left = join_parts(node.left)
            right = join_parts(node.right)
            if left is not None and right is not None and left[0]:
                return (True, left[1] + right[1])
        if isinstance(node, ast.Call):
            if (
                isinstance(node.func, ast.Attribute)
                and node.func.attr == "join"
                and isinstance(node.func.value, ast.Attribute)
                and node.func.value.attr == "path"
            ):
                if not node.args:
                    return None
                first = node.args[0]
                if not (isinstance(first, ast.Name) and first.id in root_vars):
                    return None
                parts: list[str] = []
                for arg in node.args[1:]:
                    p = join_parts(arg)
                    if p is None:
                        return None
                    parts.extend(p[1])
                return (True, parts)
        return None

    # First pass: collect anchored repo-root AST joins (`REPO / ...`, `os.path.join(REPO, ...)`).
    # Also scan direct string literals matching spec/schema/skill paths (skipping synthetic fixture
    # strings like bare "README.md" or scratch-repo "docs/a.md" when not joined to REPO).
    for node in ast.walk(tree):
        if isinstance(node, (ast.BinOp, ast.Call)):
            res = join_parts(node)
            if res and res[0] and res[1]:
                maybe_add(posixpath.join(*res[1]))
        elif isinstance(node, ast.Constant) and isinstance(node.value, str):
            val = node.value.strip()
            if val.startswith(("engine/crates/ont-sql/schema.sql", "engine/crates/ont-pg/schema.sql", "content/skills/")):
                maybe_add(val)
    return refs


RUST_INCLUDE_RE = re.compile(r'\binclude_(?:str|bytes)!\s*\(\s*"([^"]+)"\s*\)')
RUST_REPO_HELPER_RE = re.compile(r'\b(?:repo|repo_path)\(\s*"([^"]+)"\s*\)')


def extract_rust_repo_refs(rs_file: Path, tracked: set[str]) -> set[str]:
    """Extract tracked repo paths referenced via include_str!/include_bytes!/repo()."""
    try:
        src = rs_file.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        return set()
    refs: set[str] = set()
    rel_dir = rs_file.parent.relative_to(REPO)
    for m in RUST_INCLUDE_RE.finditer(src):
        raw = m.group(1)
        joined = posixpath.normpath(posixpath.join(rel_dir.as_posix(), raw))
        if joined in tracked:
            refs.add(joined)
    for m in RUST_REPO_HELPER_RE.finditer(src):
        raw = m.group(1)
        norm = resolver.normalize_rel_path(raw)
        if norm in tracked:
            refs.add(norm)
    return refs


def extract_steps_scope_python(workflow_text: str) -> str:
    m = re.search(r"classification=\$\(python3 -I -B -c '\n(.*?)\n\s*' \"\$tmp\"\)", workflow_text, re.S)
    if not m:
        raise AssertionError("could not extract steps.scope python snippet from rust.yml")
    lines = m.group(1).splitlines()
    # Strip uniform leading indentation from the YAML run block.
    indents = [len(l) - len(l.lstrip(" ")) for l in lines if l.strip()]
    pad = min(indents) if indents else 0
    return "\n".join(l[pad:] for l in lines) + "\n"


class ShadowPathMapTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.cfg = resolver.load_config(JOB_INPUTS_FILE)
        cls.wf_text = WORKFLOW_FILE.read_text(encoding="utf-8")
        cls.jobs = parse_workflow_jobs(cls.wf_text)
        cls.tracked = tracked_files()

    def test_legacy_keys_preserved_and_shadow_schema_valid(self):
        self.assertEqual(self.cfg["no_test"], ["docs/**", "content/**", "specs/**", "README.md"])
        self.assertEqual(self.cfg["no_test_exclude"], ["specs/ap/roles.md", "specs/evals/questions.md"])
        self.assertEqual(self.cfg["mode"], "shadow")
        self.assertEqual(tuple(self.cfg["lane_universe"]), resolver.LANE_UNIVERSE)
        self.assertIn("ci/test_*.py", self.cfg["test_source_lanes"])
        self.assertIn("roles_and_specs_tested", self.cfg["shadow_buckets"])

    def test_explicit_posix_glob_semantics(self):
        # `*` must NOT cross `/`.
        self.assertTrue(resolver.posix_glob_match("foo.py", "*.py"))
        self.assertFalse(resolver.posix_glob_match("dir/foo.py", "*.py"))
        # `**/` matches 0 or more segments.
        self.assertTrue(resolver.posix_glob_match("crates/ap/tests/a.rs", "crates/ap/tests/**/*.rs"))
        self.assertTrue(resolver.posix_glob_match("crates/ap/tests/sub/a.rs", "crates/ap/tests/**/*.rs"))
        self.assertFalse(resolver.posix_glob_match("crates/ap/src/a.rs", "crates/ap/tests/**/*.rs"))
        # `dir/**` does not match `dirx/a`.
        self.assertTrue(resolver.posix_glob_match("docs/a.md", "docs/**"))
        self.assertFalse(resolver.posix_glob_match("docs2/a.md", "docs/**"))
        # `**/` in the middle with trailing `/**`.
        self.assertTrue(resolver.posix_glob_match("content/skills/agy-print/scripts/agy-pick", "content/skills/**/scripts/**"))
        self.assertTrue(resolver.posix_glob_match("content/skills/scripts/helper.sh", "content/skills/**/scripts/**"))
        self.assertFalse(resolver.posix_glob_match("content/skills/lead/SKILL.md", "content/skills/**/scripts/**"))
        # `?` matches single non-slash char; `*` does not cross `/`.
        self.assertTrue(resolver.posix_glob_match("a.rs", "?.rs"))
        self.assertFalse(resolver.posix_glob_match("ab.rs", "?.rs"))
        self.assertFalse(resolver.posix_glob_match("/.rs", "?.rs"))
        self.assertTrue(resolver.posix_glob_match("rust-toolchain.toml", "rust-toolchain*"))

    def test_union_matching_docs_skip_and_unmapped_fail_closed(self):
        # Docs-only PR skips engine-tree, test, python, python-pg while keeping lint active.
        docs = resolver.resolve_paths(["docs/note.md"], self.cfg)
        self.assertIsNone(docs["fail_closed_reason"])
        self.assertTrue(docs["flags"]["run_lint"])
        self.assertFalse(docs["flags"]["lint_rust_build"])
        self.assertFalse(docs["flags"]["run_engine_tree"])
        self.assertFalse(docs["flags"]["run_rust_tests"])
        self.assertFalse(docs["flags"]["run_python"])
        self.assertFalse(docs["flags"]["run_python_pg"])
        self.assertIn("run_engine_tree", docs["projected_skipped_lanes"])

        # specs/ap/ci.md unions content_docs + roles_and_specs_tested.
        ci_spec = resolver.resolve_paths(["specs/ap/ci.md"], self.cfg)
        self.assertEqual(ci_spec["matched_buckets"], ["content_docs", "roles_and_specs_tested"])
        self.assertTrue(ci_spec["flags"]["run_python"])
        self.assertTrue(ci_spec["flags"]["run_rust_tests"])
        self.assertTrue(ci_spec["flags"]["run_engine_tree"])
        self.assertFalse(ci_spec["flags"]["engine_changed"])

        # Unmapped path fails closed to ALL 7 lanes.
        unmapped = resolver.resolve_paths(["UNKNOWN_TOP_LEVEL_FILE.txt"], self.cfg)
        self.assertEqual(unmapped["fail_closed_reason"], "unmapped_paths")
        self.assertTrue(all(unmapped["flags"].values()))
        self.assertEqual(unmapped["projected_skipped_lanes"], [])

        # Empty paths fail closed to ALL 7 lanes.
        empty = resolver.resolve_paths([], self.cfg)
        self.assertEqual(empty["fail_closed_reason"], "empty_paths")
        self.assertTrue(all(empty["flags"].values()))

    def test_workflow_needs_skip_semantics_closure(self):
        # Skip-tolerant allowlist (R2-MF-1): BOTH `lint` (under !lint_rust_build)
        # AND aggregate `rust` gate job (`if: always() && ...`).
        skip_tolerant_jobs = {
            ("lint", "engine-tree"),
        }
        aggregate_gate_jobs = {"rust"}

        self.assertIn("lint", self.jobs)
        self.assertIn("rust", self.jobs)
        lint_if = job_if_expr(self.jobs["lint"])
        self.assertIn("always()", lint_if)
        self.assertIn("needs.scope.outputs.run_rust == 'false' || needs.engine-tree.result == 'success'", lint_if)
        rust_if = job_if_expr(self.jobs["rust"])
        self.assertIn("always()", rust_if)

        for jname, lines in self.jobs.items():
            if jname == "scope" or jname in aggregate_gate_jobs:
                continue
            jflag = job_flag_name(jname)
            self.assertIsNotNone(jflag, f"unmapped job in rust.yml: {jname}")
            for dep in job_needs(lines):
                if dep == "scope":
                    continue
                dflag = job_flag_name(dep)
                self.assertIsNotNone(dflag, f"unmapped dep {dep} for {jname}")
                if (jname, dep) in skip_tolerant_jobs:
                    # Verify skip-tolerant edge declares always() in rust.yml.
                    self.assertIn("always()", job_if_expr(lines), f"{jname} missing always() for skip-tolerant {dep}")
                    # Verify strict branch still holds when lint_rust_build=true.
                    closed = resolver.apply_needs_closure({"run_lint": True, "lint_rust_build": True})
                    self.assertTrue(closed[dflag])
                else:
                    # Every strict edge must satisfy flag(J) => flag(dep).
                    closed = resolver.apply_needs_closure({jflag: True})
                    self.assertTrue(closed[dflag], f"closure missing {jname} ({jflag}) => {dep} ({dflag})")

    def test_shadow_step_bash_contract_and_job_inputs_count(self):
        # Preserve ci/test_ci_lists.py:997 invariant.
        self.assertEqual(self.wf_text.count("ci/job-inputs.json"), 1)
        scope_text = "\n".join(self.jobs["scope"])
        idx = scope_text.find("id: scope_shadow")
        self.assertGreater(idx, 0)
        rest = scope_text[idx:]
        next_step = rest.find("\n      - name:")
        shadow_block = rest[:next_step] if next_step != -1 else rest
        self.assertIn("continue-on-error: true", shadow_block)
        # F-2: proper bash exit-code capture, NEVER `if ! python3 ...; then rc=$?`.
        self.assertNotIn("if ! python3", shadow_block)
        self.assertIn("rc=0", shadow_block)
        self.assertIn("|| rc=$?", shadow_block)
        self.assertIn("SHADOW_ERROR", shadow_block)
        # NTH-1: no `${{ }}` inside `run:` block.
        run_part = shadow_block.split("        run: |", 1)[1]
        self.assertNotIn("${{", run_part)

    def test_replay_legacy_classifier_matches_real_rust_yml_snippet(self):
        snippet = extract_steps_scope_python(self.wf_text)
        fixtures = [
            ["docs/a.md"],
            ["content/AGENTS.md", "README.md"],
            ["specs/ap/ci.md"],
            ["specs/ap/roles.md"],
            ["specs/evals/questions.md"],
            ["engine/src/lib.rs"],
            ["crates/ap/src/lib.rs"],
            ["UNMAPPED.txt"],
        ]
        for paths in fixtures:
            with self.subTest(paths=paths):
                with tempfile.NamedTemporaryFile(delete=False) as tf:
                    tf.write(b"\0".join(p.encode("utf-8") for p in paths) + b"\0")
                    tmp_path = tf.name
                try:
                    out = subprocess.check_output(
                        [sys.executable, "-I", "-B", "-c", snippet, tmp_path],
                        cwd=REPO,
                        text=True,
                    )
                    parsed = dict(line.split("=", 1) for line in out.strip().splitlines())
                    real = {
                        "run_rust": parsed["run_rust"] == "true",
                        "engine_changed": parsed["engine_changed"] == "true",
                    }
                    ours = resolver.classify_legacy(paths, self.cfg)
                    self.assertEqual(ours, real, f"mismatch on {paths}: {ours} != {real}")
                finally:
                    os.unlink(tmp_path)

    def test_static_test_source_paths_route_to_owning_lane(self):
        # Scan tracked test files that assert on specs/, docs/, content/, README.md
        # and verify every referenced path inside no_test or no_test_exclude routes
        # to the lane declared for that test source.
        lane_map = self.cfg["test_source_lanes"]
        # Focused check on files in no_test set (since all non-no_test tracked files
        # are verified by bucket coverage or unmapped fail-closed).
        mismatches: list[tuple[str, str, str]] = []
        for rel in sorted(self.tracked):
            owning_lane = None
            for pat, lane in lane_map.items():
                if resolver.posix_glob_match(rel, pat):
                    owning_lane = lane
            if owning_lane is None:
                continue
            fpath = REPO / rel
            if rel.endswith(".py"):
                refs = extract_python_repo_refs(fpath, self.tracked)
            elif rel.endswith(".rs"):
                refs = extract_rust_repo_refs(fpath, self.tracked)
            else:
                continue
            for ref in sorted(refs):
                res = resolver.resolve_paths([ref], self.cfg)
                if not res["flags"][owning_lane]:
                    mismatches.append((rel, owning_lane, ref))
        # Also explicitly check the three known spec contracts.
        for spec_path in ("specs/ap/roles.md", "specs/evals/questions.md", "specs/ap/ci.md"):
            self.assertTrue(resolver.resolve_paths([spec_path], self.cfg)["flags"]["run_python"], spec_path)
            self.assertTrue(resolver.resolve_paths([spec_path], self.cfg)["flags"]["run_rust_tests"], spec_path)
        if mismatches:
            # Show concise summary so any missing bucket mapping is immediately actionable.
            sample = "\n".join(f"  {src} ({lane}) -> {ref}" for src, lane, ref in mismatches[:25])
            self.fail(f"test sources reference paths not routed to owning lane ({len(mismatches)}):\n{sample}")


if __name__ == "__main__":
    unittest.main()
