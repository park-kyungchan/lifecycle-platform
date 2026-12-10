"""Tests of ci/test-shards.json, ci/job-inputs.json, .github/workflows/rust.yml matrix shards/R3/R4, and ./check test --shard."""
import ast
import json
import os
import posixpath
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SHARDS_FILE = REPO / "ci" / "test-shards.json"
JOB_INPUTS_FILE = REPO / "ci" / "job-inputs.json"
WORKFLOW = REPO / ".github" / "workflows" / "rust.yml"
AP_TESTS_DIR = REPO / "crates" / "ap" / "tests"
CHECK_SCRIPT = REPO / "check"


def workflow_jobs(text):
    """Split rust.yml into per-job line lists without PyYAML."""
    jobs, name, below = {}, None, False
    for line in text.split("\n"):
        if line == "jobs:":
            below = True
            continue
        if not below:
            continue
        head = line[2:-1] if line.startswith("  ") and line.endswith(":") else ""
        if head and head[0] not in " -" and " " not in head and ":" not in head:
            name = head
            jobs[name] = []
        elif name is not None:
            jobs[name].append(line)
    return jobs


def parse_test_matrix_shards(workflow_text):
    """Read `strategy.matrix.shard: [...]` from the `test` job of rust.yml as text."""
    jobs = workflow_jobs(workflow_text)
    if "test" not in jobs:
        raise AssertionError("missing `test` job in .github/workflows/rust.yml")
    in_strategy = False
    in_matrix = False
    for line in jobs["test"]:
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        indent = len(line) - len(line.lstrip(" "))
        if line == "    strategy:":
            in_strategy = True
            in_matrix = False
            continue
        if in_strategy and indent <= 4:
            in_strategy = False
            in_matrix = False
        if in_strategy and line == "      matrix:":
            in_matrix = True
            continue
        if in_matrix and indent <= 6:
            in_matrix = False
        if in_matrix:
            m = re.match(r"^\s+shard:\s*\[([^\]]*)\]\s*$", line)
            if m:
                return [item.strip().strip("'\"") for item in m.group(1).split(",") if item.strip()]
    raise AssertionError("missing `strategy.matrix.shard: [...]` in `test` job")


def validate_shards(shards, test_stems, matrix_names):
    """Validate ci/test-shards.json against crates/ap/tests/*.rs and the workflow matrix."""
    errors = []
    if not isinstance(shards, dict):
        return ["ci/test-shards.json must be a JSON object"]
    if "tail" not in shards or shards["tail"] != []:
        errors.append("`tail` entry must exist and be an empty list")
    binary_shards = [k for k in shards if k != "tail"]
    if len(binary_shards) != 3:
        errors.append(f"expected 3 test-binary shard entries, got {len(binary_shards)}: {binary_shards}")

    seen = {}
    for shard_name in binary_shards:
        items = shards[shard_name]
        if not isinstance(items, list) or not items or not all(isinstance(x, str) and x for x in items):
            errors.append(f"shard {shard_name!r} must be a non-empty list of test names")
            continue
        for item in items:
            if item.endswith(".rs"):
                errors.append(f"shard {shard_name!r} entry {item!r} must not end with .rs")
            seen.setdefault(item, []).append(shard_name)

    stem_set = set(test_stems)
    for stem in sorted(stem_set):
        holders = seen.get(stem, [])
        if len(holders) == 0:
            errors.append(f"test binary {stem!r} is in no shard entry")
        elif len(holders) > 1:
            errors.append(f"test binary {stem!r} is in multiple shard entries: {holders}")

    for name, holders in sorted(seen.items()):
        if name not in stem_set:
            errors.append(f"shard entry {holders} names missing test binary {name!r}")

    if list(shards.keys()) != list(matrix_names):
        errors.append(
            f"workflow matrix shards {list(matrix_names)} != ci/test-shards.json entries {list(shards.keys())}"
        )
    return errors


FAKE_CARGO = r"""#!/usr/bin/env python3
import json
import os
import sys
from pathlib import Path

log_path = Path(os.environ["FAKE_CARGO_LOG"])
with log_path.open("a", encoding="utf-8") as f:
    f.write(json.dumps(sys.argv[1:]) + "\n")

args = sys.argv[1:]
target_dir = Path(os.environ.get("CARGO_TARGET_DIR", Path.cwd() / "target"))
debug_dir = target_dir / "debug"
debug_dir.mkdir(parents=True, exist_ok=True)
ap_bin = debug_dir / "ap"
if not ap_bin.exists():
    ap_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    ap_bin.chmod(0o755)

if "--no-run" in args and "--message-format=json" in args:
    for name in ("run", "measure"):
        exe = debug_dir / f"fake_{name}"
        exe.write_text(
            f'#!/usr/bin/env python3\nimport os, sys\n'
            f'with open(os.environ["FAKE_STEPS_LOG"], "a") as f:\n'
            f'    f.write("ignored:{name} " + " ".join(sys.argv[1:]) + "\\n")\n',
            encoding="utf-8",
        )
        exe.chmod(0o755)
        print(json.dumps({
            "reason": "compiler-artifact",
            "target": {"name": name},
            "executable": str(exe),
        }))
"""


class CiShardListsTest(unittest.TestCase):
    """ci/test-shards.json covers every test binary once and matches .github/workflows/rust.yml."""

    # spec: specs/ap/ci.md#R2
    def test_shards_cover_every_ap_test_binary_once_and_match_workflow(self):
        shards = json.loads(SHARDS_FILE.read_text(encoding="utf-8"))
        stems = sorted(p.stem for p in AP_TESTS_DIR.glob("*.rs"))
        workflow_text = WORKFLOW.read_text(encoding="utf-8")
        matrix_names = parse_test_matrix_shards(workflow_text)
        errors = validate_shards(shards, stems, matrix_names)
        self.assertEqual(errors, [], "\n".join(errors))

        jobs = workflow_jobs(workflow_text)
        test_job = "\n".join(jobs["test"])
        self.assertIn("shared-key: test-${{ matrix.shard }}", test_job)
        self.assertIn("run: ./check test --shard ${{ matrix.shard }}", test_job)
        rust_job = "\n".join(jobs["rust"])
        self.assertIn("    needs: [python, lint, test, engine]", rust_job)
        self.assertIn("TEST_RESULT: ${{ needs.test.result }}", rust_job)
        self.assertIn('[ "$TEST_RESULT" = success ]', rust_job)

    # spec: specs/ap/ci.md#R2
    def test_validate_shards_rejects_missing_duplicate_and_mismatched_entries(self):
        base_shards = {"a": ["t1"], "b": ["t2"], "c": ["t3"], "tail": []}
        stems = ["t1", "t2", "t3"]
        matrix = ["a", "b", "c", "tail"]
        self.assertEqual(validate_shards(base_shards, stems, matrix), [])

        missing = {"a": ["t1"], "b": ["t2"], "c": ["t3"], "tail": []}
        errs_missing = validate_shards(missing, ["t1", "t2", "t3", "t4"], matrix)
        self.assertTrue(any("t4" in e and "no shard" in e for e in errs_missing), errs_missing)

        dup = {"a": ["t1", "t2"], "b": ["t2"], "c": ["t3"], "tail": []}
        errs_dup = validate_shards(dup, stems, matrix)
        self.assertTrue(any("t2" in e and "multiple" in e for e in errs_dup), errs_dup)

        unknown = {"a": ["t1", "ghost"], "b": ["t2"], "c": ["t3"], "tail": []}
        errs_unknown = validate_shards(unknown, stems, matrix)
        self.assertTrue(any("ghost" in e and "missing test binary" in e for e in errs_unknown), errs_unknown)

        bad_matrix = validate_shards(base_shards, stems, ["a", "b", "c"])
        self.assertTrue(any("workflow matrix shards" in e for e in bad_matrix), bad_matrix)

        nonempty_tail = {"a": ["t1"], "b": ["t2"], "c": ["t3"], "tail": ["t1"]}
        errs_tail = validate_shards(nonempty_tail, stems, matrix)
        self.assertTrue(any("tail" in e for e in errs_tail), errs_tail)

    # spec: specs/ap/ci.md#R2
    def test_check_shard_usage_errors_exit_2(self):
        env = {k: v for k, v in os.environ.items() if k not in ("CHECK_SKIPS", "CHECK_SKIPS_KEEP")}
        cases = [
            ("test", "--shard"),
            ("test", "--shard", ""),
            ("test", "--shard", "no-such-shard"),
            ("lint", "--shard", "run"),
            ("python", "--shard", "run"),
            ("content", "--shard", "run"),
            ("engine", "--shard", "run"),
            ("all", "--shard", "run"),
            ("--shard", "run"),
            ("test", "--shard", "run", "extra"),
        ]
        for args in cases:
            with self.subTest(args=args):
                res = subprocess.run(
                    ["bash", str(CHECK_SCRIPT), *args],
                    cwd=REPO,
                    env=env,
                    capture_output=True,
                    text=True,
                    timeout=30,
                )
                self.assertEqual(res.returncode, 2, (args, res.stdout, res.stderr))
                self.assertIn("usage:", res.stderr, (args, res.stderr))


class CheckShardDispatchTest(unittest.TestCase):
    """./check test --shard <name> and ./check test dispatch the expected commands in scratch trees."""

    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="check-shards-test."))
        self.addCleanup(shutil.rmtree, self.root, True)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.cargo_log = self.root / "cargo.log"
        self.steps_log = self.root / "steps.log"

        cargo = self.bin / "cargo"
        cargo.write_text(FAKE_CARGO, encoding="utf-8")
        cargo.chmod(0o755)

        repo = self.repo = self.root / "repo"
        for d in ("ci", "scripts", "ontology", "engine"):
            (repo / d).mkdir(parents=True)
        shutil.copy2(CHECK_SCRIPT, repo / "check")
        shutil.copy2(SHARDS_FILE, repo / "ci" / "test-shards.json")

        (repo / "ci" / "engine.sh").write_text(
            "#!/bin/sh\n"
            "echo 'engine.sh' >> \"$FAKE_STEPS_LOG\"\n"
            f"echo '{self.bin / 'ont'}'\n",
            encoding="utf-8",
        )
        (self.bin / "ont").write_text("#!/bin/sh\necho 'ont 0.1.0 fake'\n", encoding="utf-8")
        (self.bin / "ont").chmod(0o755)

        for rel, label in [
            ("scripts/test-install-ap.sh", "test-install-ap.sh"),
            ("ci/host-run-scope.sh", "host-run-scope.sh"),
            ("ontology/rehearsal.sh", "rehearsal.sh"),
            ("scripts/test-deliver.sh", "test-deliver.sh"),
        ]:
            (repo / rel).write_text(
                f"#!/bin/sh\necho '{label}' >> \"$FAKE_STEPS_LOG\"\necho 'ok'\n",
                encoding="utf-8",
            )

        for py in ("test_lesson_replay.py", "test_intake_suite.py", "test_question_set.py"):
            (repo / "ci" / py).write_text(
                "import os, unittest\n"
                "class T(unittest.TestCase):\n"
                "    def test_ok(self):\n"
                "        with open(os.environ['FAKE_STEPS_LOG'], 'a') as f:\n"
                f"            f.write('{py}\\n')\n",
                encoding="utf-8",
            )

    def run_check(self, *args):
        self.cargo_log.unlink(missing_ok=True)
        self.steps_log.unlink(missing_ok=True)
        env = {
            "PATH": f"{self.bin}:{os.environ.get('PATH', '/usr/bin:/bin')}",
            "HOME": str(self.root),
            "TMPDIR": str(self.root),
            "HOST_CARGO_LOCK": str(self.root / "absent.lock"),
            "FAKE_CARGO_LOG": str(self.cargo_log),
            "FAKE_STEPS_LOG": str(self.steps_log),
        }
        res = subprocess.run(
            ["bash", str(self.repo / "check"), *args],
            cwd=self.repo,
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        cargo_calls = [json.loads(ln) for ln in self.cargo_log.read_text(encoding="utf-8").splitlines()] if self.cargo_log.exists() else []
        steps = self.steps_log.read_text(encoding="utf-8").splitlines() if self.steps_log.exists() else []
        return res, cargo_calls, steps

    # spec: specs/ap/ci.md#R2
    def test_non_tail_shard_runs_only_its_test_binaries(self):
        shards = json.loads(SHARDS_FILE.read_text(encoding="utf-8"))
        for shard_name in [k for k in shards if k != "tail"]:
            with self.subTest(shard=shard_name):
                res, cargo_calls, steps = self.run_check("test", "--shard", shard_name)
                self.assertEqual(res.returncode, 0, res.stderr)
                self.assertEqual(res.stdout.splitlines()[-1], f"check: ok (test {shard_name})")
                expected_args = ["test", "--locked", "-p", "ap"]
                for name in shards[shard_name]:
                    expected_args.extend(["--test", name])
                self.assertEqual(cargo_calls, [expected_args])
                self.assertEqual(steps, [])

    # spec: specs/ap/ci.md#R2
    def test_tail_shard_runs_lib_bins_doc_and_all_other_test_steps(self):
        res, cargo_calls, steps = self.run_check("test", "--shard", "tail")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(res.stdout.splitlines()[-1], "check: ok (test tail)")
        self.assertEqual(
            cargo_calls,
            [
                ["test", "--locked", "-p", "ap", "--lib", "--bins"],
                ["test", "--locked", "-p", "ap", "--doc"],
                ["test", "--locked", "-p", "ap", "--test", "run", "--test", "measure", "--no-run", "--message-format=json"],
            ],
        )
        self.assertEqual(
            steps,
            [
                "engine.sh",
                "test-install-ap.sh",
                "host-run-scope.sh",
                "rehearsal.sh",
                "ignored:run --ignored --test-threads=1 --quiet",
                "ignored:measure --ignored --test-threads=1 --quiet",
                "test_lesson_replay.py",
                "test_intake_suite.py",
                "test_question_set.py",
                "test-deliver.sh",
            ],
        )

    # spec: specs/ap/ci.md#R2
    def test_unsharded_test_mode_runs_workspace_and_all_steps(self):
        res, cargo_calls, steps = self.run_check("test")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(res.stdout.splitlines()[-1], "check: ok (test)")
        self.assertEqual(
            cargo_calls,
            [
                ["test", "--workspace", "--locked"],
                ["test", "--locked", "-p", "ap", "--test", "run", "--test", "measure", "--no-run", "--message-format=json"],
            ],
        )
        self.assertIn("engine.sh", steps)
        self.assertIn("test-install-ap.sh", steps)
        self.assertIn("test-deliver.sh", steps)


def matches_pattern(rel_path, pattern):
    """Match a repository-root relative path against a ci/job-inputs.json pattern."""
    norm = posixpath.normpath(rel_path.lstrip("./"))
    if pattern.endswith("/**"):
        return norm.startswith(pattern[:-2])
    return norm == pattern


def in_no_test_set(rel_path, job_inputs):
    """True when rel_path matches `no_test` and none of `no_test_exclude`."""
    norm = posixpath.normpath(rel_path.lstrip("./"))
    if any(matches_pattern(norm, pat) for pat in job_inputs.get("no_test_exclude", [])):
        return False
    return any(matches_pattern(norm, pat) for pat in job_inputs["no_test"])


def strip_rust_comments(text):
    """Replace Rust line and block comments with spaces while keeping string literals intact."""
    out = []
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        nxt = text[i + 1] if i + 1 < n else ""
        if ch == "/" and nxt == "/":
            while i < n and text[i] != "\n":
                out.append(" ")
                i += 1
            continue
        if ch == "/" and nxt == "*":
            out.append("  ")
            i += 2
            depth = 1
            while i < n and depth > 0:
                if text[i : i + 2] == "/*":
                    out.append("  ")
                    depth += 1
                    i += 2
                elif text[i : i + 2] == "*/":
                    out.append("  ")
                    depth -= 1
                    i += 2
                else:
                    out.append("\n" if text[i] == "\n" else " ")
                    i += 1
            continue
        if ch == "r" and (nxt == '"' or nxt == "#"):
            j = i + 1
            hashes = 0
            while j < n and text[j] == "#":
                hashes += 1
                j += 1
            if j < n and text[j] == '"':
                end_seq = '"' + "#" * hashes
                end = text.find(end_seq, j + 1)
                if end == -1:
                    out.append(text[i:])
                    break
                end += len(end_seq)
                out.append(text[i:end])
                i = end
                continue
        if ch == '"':
            j = i + 1
            while j < n:
                if text[j] == "\\":
                    j += 2
                elif text[j] == '"':
                    j += 1
                    break
                else:
                    j += 1
            out.append(text[i:j])
            i = j
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def find_crate_root(rs_path, repo_root):
    """Nearest ancestor directory holding Cargo.toml, relative to repo_root."""
    cur = rs_path.parent
    while True:
        if (cur / "Cargo.toml").is_file():
            return cur.relative_to(repo_root).as_posix()
        if cur == repo_root or cur.parent == cur:
            return rs_path.parent.relative_to(repo_root).as_posix()
        cur = cur.parent


def norm_repo_rel(base_rel, rel):
    """Resolve rel against base_rel (both repo-root relative) using POSIX path normalization."""
    joined = rel if base_rel in ("", ".") else f"{base_rel}/{rel}"
    norm = posixpath.normpath(joined)
    return None if norm.startswith("..") or norm.startswith("/") else norm


def extract_balanced_parens(text, open_idx):
    """Return the substring inside (...) starting at open_idx, handling string literals."""
    i = open_idx + 1
    depth = 1
    n = len(text)
    while i < n and depth > 0:
        ch = text[i]
        if ch == '"':
            i += 1
            while i < n:
                if text[i] == "\\":
                    i += 2
                elif text[i] == '"':
                    i += 1
                    break
                else:
                    i += 1
            continue
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
            if depth == 0:
                return text[open_idx + 1 : i]
        i += 1
    return text[open_idx + 1 :]


def scan_rust_reads(repo_root):
    """Resolve static repo-root path reads in Rust files under crates/ and engine/."""
    reads = []
    manifest_pat = re.compile(r'env!\(\s*"CARGO_MANIFEST_DIR"\s*\)')
    include_pat = re.compile(r'\b(?:include_str|include_bytes)!\(\s*"([^"]+)"\s*\)')
    concat_pat = re.compile(r'\bconcat!\(')
    format_manifest_pat = re.compile(r'\bformat!\(\s*"\{\}/([^"{}]+)"\s*,\s*env!\(\s*"CARGO_MANIFEST_DIR"\s*\)\s*\)')
    path_join_pat = re.compile(
        r'(?:(?:std::path::)?Path::new|(?:std::path::)?PathBuf::from)\(\s*env!\(\s*"CARGO_MANIFEST_DIR"\s*\)\s*\)'
        r'((?:\s*\.join\(\s*"[^"]+"\s*\))+)'
    )
    let_manifest_pat = re.compile(
        r'\blet\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?::[^=]+)?=\s*'
        r'(?:(?:std::path::)?Path::new|(?:std::path::)?PathBuf::from)\(\s*env!\(\s*"CARGO_MANIFEST_DIR"\s*\)\s*\)'
        r'((?:\s*\.join\(\s*"[^"]+"\s*\))*)'
    )
    repo_fn_pat = re.compile(
        r'\bfn\s+repo\s*\([^)]*\)[^{]*\{[^}]*env!\(\s*"CARGO_MANIFEST_DIR"\s*\)'
        r'[^}]*\.join\(\s*"([^"]+)"\s*\)'
    )
    join_str_pat = re.compile(r'\.join\(\s*"([^"]+)"\s*\)')
    str_lit_pat = re.compile(r'"([^"]*)"')

    for top in ("crates", "engine"):
        top_dir = repo_root / top
        if not top_dir.is_dir():
            continue
        for rs_path in sorted(top_dir.rglob("*.rs")):
            raw = rs_path.read_text(encoding="utf-8", errors="replace")
            code = strip_rust_comments(raw)
            file_rel = rs_path.relative_to(repo_root).as_posix()
            file_dir_rel = rs_path.parent.relative_to(repo_root).as_posix()
            crate_rel = find_crate_root(rs_path, repo_root)

            for m in include_pat.finditer(code):
                resolved = norm_repo_rel(file_dir_rel, m.group(1))
                if resolved:
                    reads.append((file_rel, "include", resolved))

            for m in concat_pat.finditer(code):
                inner = extract_balanced_parens(code, m.end() - 1)
                if not manifest_pat.search(inner):
                    continue
                after_manifest = manifest_pat.split(inner, maxsplit=1)[1]
                suffix = "".join(str_lit_pat.findall(after_manifest)).lstrip("/")
                if suffix:
                    resolved = norm_repo_rel(crate_rel, suffix)
                    if resolved:
                        reads.append((file_rel, "concat_manifest", resolved))

            for m in format_manifest_pat.finditer(code):
                resolved = norm_repo_rel(crate_rel, m.group(1))
                if resolved:
                    reads.append((file_rel, "format_manifest", resolved))

            for m in path_join_pat.finditer(code):
                parts = join_str_pat.findall(m.group(1))
                cur = crate_rel
                for part in parts:
                    cur = norm_repo_rel(cur, part)
                    if cur is None:
                        break
                if cur:
                    reads.append((file_rel, "manifest_join", cur))

            var_bases = {}
            for m in let_manifest_pat.finditer(code):
                cur = crate_rel
                for part in join_str_pat.findall(m.group(2)):
                    cur = norm_repo_rel(cur, part)
                    if cur is None:
                        break
                if cur:
                    var_bases[m.group(1)] = cur

            for var, base_rel in var_bases.items():
                var_join_pat = re.compile(rf'\b{re.escape(var)}((?:\s*\.join\(\s*"[^"]+"\s*\))+)')
                for m in var_join_pat.finditer(code):
                    cur = base_rel
                    for part in join_str_pat.findall(m.group(1)):
                        cur = norm_repo_rel(cur, part)
                        if cur is None:
                            break
                    if cur:
                        reads.append((file_rel, "manifest_var_join", cur))

            repo_fn_m = repo_fn_pat.search(code)
            if repo_fn_m:
                repo_base = norm_repo_rel(crate_rel, repo_fn_m.group(1)) or "."
                for m in re.finditer(r'\brepo\(\s*"([^"]+)"\s*\)', code):
                    resolved = norm_repo_rel(repo_base, m.group(1))
                    if resolved:
                        reads.append((file_rel, "repo_helper", resolved))
                for m in re.finditer(r'\brepo\(\s*&\s*format!\(\s*"([^"{}]+)\{[^"]*"', code):
                    prefix = m.group(1).rstrip("/")
                    if prefix:
                        resolved = norm_repo_rel(repo_base, prefix)
                        if resolved:
                            reads.append((file_rel, "repo_helper_prefix", resolved))
    return reads


def scan_python_path_joins(py_path, repo_root, source_text=None):
    """Resolve Python pathlib `/` joins anchored at HERE/ROOT/REPO/Path(__file__) to repo-root paths."""
    src = py_path.read_text(encoding="utf-8", errors="replace") if source_text is None else source_text
    tree = ast.parse(src, filename=str(py_path))
    file_rel = py_path.relative_to(repo_root).as_posix()
    file_dir_rel = py_path.parent.relative_to(repo_root).as_posix()

    env = {}
    reads = []

    def eval_path_expr(node):
        if isinstance(node, ast.Name):
            return env.get(node.id)
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            return node.value
        if isinstance(node, ast.Attribute) and node.attr == "parent":
            base = eval_path_expr(node.value)
            if isinstance(base, str):
                return norm_repo_rel(base, "..")
        if isinstance(node, ast.Call):
            if isinstance(node.func, ast.Attribute) and node.func.attr == "resolve":
                return eval_path_expr(node.func.value)
            if isinstance(node.func, ast.Name) and node.func.id == "Path" and len(node.args) == 1:
                arg = node.args[0]
                if isinstance(arg, ast.Name) and arg.id == "__file__":
                    return file_rel
                val = eval_path_expr(arg)
                if isinstance(val, str):
                    return val
        if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div):
            left = eval_path_expr(node.left)
            right = node.right
            if isinstance(left, str) and isinstance(right, ast.Constant) and isinstance(right.value, str):
                return norm_repo_rel(left, right.value)
        return None

    inner_divs = {
        id(node.left)
        for node in ast.walk(tree)
        if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div)
    }

    for stmt in ast.walk(tree):
        if isinstance(stmt, ast.Assign):
            val = eval_path_expr(stmt.value)
            if isinstance(val, str):
                is_join = isinstance(stmt.value, ast.BinOp) and isinstance(stmt.value.op, ast.Div)
                for tgt in stmt.targets:
                    if isinstance(tgt, ast.Name):
                        env[tgt.id] = val
                if is_join and id(stmt.value) not in inner_divs and val not in (".", file_rel, file_dir_rel):
                    reads.append((file_rel, "python_path", val))
        elif isinstance(stmt, ast.BinOp) and isinstance(stmt.op, ast.Div) and id(stmt) not in inner_divs:
            val = eval_path_expr(stmt)
            if isinstance(val, str) and val not in (".", file_rel, file_dir_rel):
                reads.append((file_rel, "python_path", val))
    return reads


def parse_after_build_tests(check_text):
    """Extract the `after_build` test filenames from the repository `check` script."""
    m = re.search(r'^after_build="([^"]+)"', check_text, re.MULTILINE)
    if not m:
        raise AssertionError("missing after_build=... in check")
    return m.group(1).split()


def scan_check_mode_test_paths(repo_root):
    """Extract repo-root paths read by steps of `./check test` (lines 148-286 and invoked scripts)."""
    check_text = (repo_root / "check").read_text(encoding="utf-8")
    lines = check_text.splitlines()
    start_idx = next(i for i, ln in enumerate(lines) if ln.startswith("engine_steps()"))
    mode_test_lines = lines[start_idx:]

    reads = []
    invoked_scripts = []
    # 1. Direct script / data references in check's mode test block.
    in_engine_steps = False
    for ln in mode_test_lines:
        s = ln.strip()
        if s.startswith("engine_steps()"):
            in_engine_steps = True
            continue
        if in_engine_steps and s == "}":
            in_engine_steps = False
            continue
        if s.startswith("#"):
            continue
        base = "engine" if in_engine_steps else "."
        for m in re.finditer(r'(?:bash|sh)\s+([A-Za-z0-9_./-]+\.sh)', s):
            resolved = norm_repo_rel(base, m.group(1))
            if resolved:
                reads.append(("check", "check_shell_step", resolved))
                invoked_scripts.append(repo_root / resolved)
        for m in re.finditer(r'\bpython3\b[^#\n]*?\s([A-Za-z0-9_./-]+\.py)\b', s):
            resolved = norm_repo_rel(base, m.group(1))
            if resolved:
                reads.append(("check", "check_python_step", resolved))
                invoked_scripts.append(repo_root / resolved)
        if "ci/test-shards.json" in s:
            reads.append(("check", "check_data", "ci/test-shards.json"))

    # 2. Scan invoked shell scripts for anchored repo-root reads and embedded Python Path joins.
    py_block_pat = re.compile(r"<<'PY'\n(.*?)\nPY", re.DOTALL)
    for script_path in invoked_scripts:
        if not script_path.is_file() or script_path.suffix == ".py":
            continue
        text = script_path.read_text(encoding="utf-8", errors="replace")
        script_rel = script_path.relative_to(repo_root).as_posix()
        script_dir_rel = script_path.parent.relative_to(repo_root).as_posix()

        for m in py_block_pat.finditer(text):
            reads.extend(scan_python_path_joins(script_path, repo_root, source_text=m.group(1)))

        repo_vars = {}
        for ln in text.splitlines():
            s = ln.strip()
            if s.startswith("#"):
                continue
            vm = re.match(r'^([A-Za-z_][A-Za-z0-9_]*)=.*\$\(dirname.*\$0.*\)\s*/\.\.', s)
            if vm:
                repo_vars[vm.group(1)] = norm_repo_rel(script_dir_rel, "..") or "."
            vm2 = re.match(r'^([A-Za-z_][A-Za-z0-9_]*)=.*\$\{?BASH_SOURCE', s)
            if vm2:
                repo_vars[vm2.group(1)] = script_dir_rel
            for var, base_rel in repo_vars.items():
                for rm in re.finditer(rf'\$\{{?{re.escape(var)}\}}?/([A-Za-z0-9_./-]+)', s):
                    resolved = norm_repo_rel(base_rel, rm.group(1))
                    if resolved:
                        reads.append((script_rel, "shell_var_path", resolved))
    return reads


def eval_gha_draft_eq_false(draft_val):
    """Evaluate `github.event.pull_request.draft == false` under GitHub Actions coercion rules."""
    def coerce_num(v):
        if v is None or v is False:
            return 0
        if v is True:
            return 1
        return v

    return coerce_num(draft_val) == coerce_num(False)


def eval_gha_job_if(expr, draft_val, always_ok=True):
    """Evaluate the two allowed job-level `if:` expressions from rust.yml."""
    if expr == "github.event.pull_request.draft == false":
        return eval_gha_draft_eq_false(draft_val)
    if expr == "always() && github.event.pull_request.draft == false":
        return always_ok and eval_gha_draft_eq_false(draft_val)
    raise AssertionError(f"unexpected job if expression: {expr!r}")


def extract_test_scope_script(workflow_text):
    """Extract the `run:` shell script from the `test` job's `id: scope` step."""
    jobs = workflow_jobs(workflow_text)
    test_lines = jobs["test"]
    in_scope = False
    in_run = False
    script_lines = []
    for line in test_lines:
        if line.strip() == "id: scope":
            in_scope = True
            continue
        if in_scope and line.startswith("      - "):
            break
        if in_scope and line == "        run: |":
            in_run = True
            continue
        if in_run:
            if line and not line.startswith("          "):
                break
            script_lines.append(line[10:] if line.startswith("          ") else "")
    if not script_lines:
        raise AssertionError("missing `run: |` in `test` job's `id: scope` step")
    return "\n".join(script_lines) + "\n"


class NoTestInputsTest(unittest.TestCase):
    """ci/job-inputs.json defines R3's no_test set and no mode-test reader reads any path in it."""

    # spec: specs/ap/ci.md#R3
    def test_job_inputs_schema_and_pattern_matching(self):
        cfg = json.loads(JOB_INPUTS_FILE.read_text(encoding="utf-8"))
        self.assertEqual(cfg["no_test"], ["docs/**", "content/**", "specs/**", "README.md"])
        self.assertEqual(cfg["no_test_exclude"], ["specs/ap/roles.md", "specs/evals/questions.md"])

        for yes in [
            "docs/designs/cicd-merge-lifecycle.md",
            "docs/a.md",
            "content/AGENTS.md",
            "content/README.md",
            "content/skills/lead/SKILL.md",
            "specs/ap/ci.md",
            "specs/ap/unit.md",
            "README.md",
        ]:
            with self.subTest(included=yes):
                self.assertTrue(in_no_test_set(yes, cfg))

        for no in [
            "specs/ap/roles.md",
            "specs/evals/questions.md",
            "crates/ap/README.md",
            "deploy/README.md",
            "evals/README.md",
            "engine/README.md",
            "engine/specs/ont/action.md",
            "crates/ap/src/lib.rs",
            "check",
            "ci/job-inputs.json",
            "docs_extra/x.md",
            "README.md.bak",
        ]:
            with self.subTest(excluded=no):
                self.assertFalse(in_no_test_set(no, cfg))

    # spec: specs/ap/ci.md#R3
    def test_no_rust_source_reads_a_path_in_the_no_test_set(self):
        cfg = json.loads(JOB_INPUTS_FILE.read_text(encoding="utf-8"))
        reads = scan_rust_reads(REPO)
        resolved_paths = {p for _, _, p in reads}
        # Verify the scanner resolves real-repo reads across crates/ and engine/ to repo-root paths.
        for expected in [
            "crates/ap/README.md",
            "deploy/README.md",
            "specs/ap/roles.md",
            "engine/specs/ont/action.md",
            "evals/prices.tsv",
            "ontology/work.schema.json",
        ]:
            self.assertIn(expected, resolved_paths, f"scanner missed expected Rust read {expected}")
        hits = [(src, kind, path) for src, kind, path in reads if in_no_test_set(path, cfg)]
        self.assertEqual(hits, [], f"Rust source reads path in no_test set: {hits}")

    # spec: specs/ap/ci.md#R3
    def test_no_mode_test_step_or_ci_test_reads_a_path_in_the_no_test_set(self):
        cfg = json.loads(JOB_INPUTS_FILE.read_text(encoding="utf-8"))
        check_reads = scan_check_mode_test_paths(REPO)
        check_hits = [(src, kind, path) for src, kind, path in check_reads if in_no_test_set(path, cfg)]
        self.assertEqual(check_hits, [], f"mode test step reads path in no_test set: {check_hits}")

        after_build = parse_after_build_tests(CHECK_SCRIPT.read_text(encoding="utf-8"))
        self.assertEqual(after_build, ["test_lesson_replay.py", "test_intake_suite.py", "test_question_set.py"])
        ci_reads = []
        for test_name in after_build:
            ci_reads.extend(scan_python_path_joins(REPO / "ci" / test_name, REPO))

        ci_paths = {p for _, _, p in ci_reads}
        self.assertIn("specs/evals/questions.md", ci_paths)
        self.assertIn("evals/README.md", ci_paths)
        self.assertIn("ontology/work.schema.json", ci_paths)
        ci_hits = [(src, kind, path) for src, kind, path in ci_reads if in_no_test_set(path, cfg)]
        self.assertEqual(ci_hits, [], f"mode-test ci file reads path in no_test set: {ci_hits}")

    # spec: specs/ap/ci.md#R3
    def test_scanners_catch_planted_no_test_reads_across_all_three_classes(self):
        cfg = json.loads(JOB_INPUTS_FILE.read_text(encoding="utf-8"))
        with tempfile.TemporaryDirectory(prefix="r3-scanner-test.") as td:
            tmp = Path(td)
            (tmp / "crates" / "ap" / "tests").mkdir(parents=True)
            (tmp / "crates" / "ap" / "Cargo.toml").write_text("[package]\nname='ap'\n", encoding="utf-8")
            (tmp / "crates" / "ap" / "tests" / "bad.rs").write_text(
                'const D: &str = include_str!("../../../docs/note.md");\n'
                'fn f() {\n'
                '    let _ = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../content/AGENTS.md");\n'
                '    let _ = repo("specs/ap/ci.md");\n'
                '}\n'
                'fn repo(p: &str) -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(p) }\n',
                encoding="utf-8",
            )
            (tmp / "engine" / "crates" / "ont" / "tests").mkdir(parents=True)
            (tmp / "engine" / "crates" / "ont" / "Cargo.toml").write_text("[package]\nname='ont'\n", encoding="utf-8")
            (tmp / "engine" / "crates" / "ont" / "tests" / "ok.rs").write_text(
                'const S: &[u8] = include_bytes!("../../../specs/ont/action.md");\n',
                encoding="utf-8",
            )
            rust_hits = {p for _, _, p in scan_rust_reads(tmp) if in_no_test_set(p, cfg)}
            self.assertEqual(rust_hits, {"docs/note.md", "content/AGENTS.md", "specs/ap/ci.md"})

            (tmp / "scripts").mkdir(parents=True)
            (tmp / "scripts" / "step.sh").write_text(
                '#!/usr/bin/env bash\n'
                'REPO=$(cd -- "$(dirname -- "$0")/.." && pwd -P)\n'
                'cat "$REPO/content/AGENTS.md" > /dev/null\n',
                encoding="utf-8",
            )
            (tmp / "check").write_text(
                "engine_steps() {\n  :\n}\n"
                "bash scripts/step.sh\n"
                'if [ "$mode" = test ]; then\n  exit 0\nfi\n',
                encoding="utf-8",
            )
            step_hits = {p for _, _, p in scan_check_mode_test_paths(tmp) if in_no_test_set(p, cfg)}
            self.assertEqual(step_hits, {"content/AGENTS.md"})

            (tmp / "ci").mkdir(parents=True)
            py_bad = tmp / "ci" / "test_bad.py"
            py_bad.write_text(
                'from pathlib import Path\n'
                'HERE = Path(__file__).resolve().parent\n'
                'ROOT = HERE.parent\n'
                'BAD = ROOT / "specs" / "ap" / "unit.md"\n',
                encoding="utf-8",
            )
            py_hits = {p for _, _, p in scan_python_path_joins(py_bad, tmp) if in_no_test_set(p, cfg)}
            self.assertEqual(py_hits, {"specs/ap/unit.md"})


class WorkflowDraftAndScopeTest(unittest.TestCase):
    """Tests of .github/workflows/rust.yml against R3 (no_test scope) and R4 (drafts)."""

    def setUp(self):
        self.text = WORKFLOW.read_text(encoding="utf-8")
        self.jobs = workflow_jobs(self.text)

    # spec: specs/ap/ci.md#R3
    def test_python_and_lint_run_for_every_change_and_lint_keeps_docs_branch(self):
        python_job = "\n".join(self.jobs["python"])
        self.assertNotIn("job-inputs.json", python_job)
        self.assertIn("run: ./check python", python_job)

        lint_job = "\n".join(self.jobs["lint"])
        self.assertNotIn("job-inputs.json", lint_job)
        self.assertIn("run: ./check content", lint_job)
        self.assertIn("run: ./check lint", lint_job)

    # spec: specs/ap/ci.md#R3
    def test_test_scope_step_skips_only_no_test_paths_with_valid_base(self):
        script = extract_test_scope_script(self.text)
        with tempfile.TemporaryDirectory(prefix="r3-scope-test.") as td:
            root = Path(td)
            repo = root / "repo"
            repo.mkdir()
            git_env = {
                "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                "HOME": str(root),
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_GLOBAL": "/dev/null",
            }

            def git(*args):
                return subprocess.run(
                    ["git", *args], cwd=repo, env=git_env, check=True, capture_output=True, text=True
                ).stdout.strip()

            def commit(rel, body="x\n", msg="commit"):
                p = repo / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(body, encoding="utf-8")
                git("add", rel)
                git("-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", msg)
                return git("rev-parse", "HEAD")

            git("init", "-q", "-b", "main")
            (repo / "ci").mkdir(parents=True)
            shutil.copy2(JOB_INPUTS_FILE, repo / "ci" / "job-inputs.json")
            git("add", "ci/job-inputs.json")
            git("-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "init")
            base = git("rev-parse", "HEAD")

            def run_scope(base_sha, head_sha, event="pull_request", ref="refs/pull/1/merge"):
                gh_out = root / "gh.out"
                gh_out.unlink(missing_ok=True)
                env = dict(
                    git_env,
                    BASE_SHA=base_sha,
                    HEAD_SHA=head_sha,
                    GITHUB_EVENT_NAME=event,
                    GITHUB_REF=ref,
                    GITHUB_OUTPUT=str(gh_out),
                )
                r = subprocess.run(["bash", "-c", script], cwd=repo, env=env, capture_output=True, text=True)
                self.assertEqual(r.returncode, 0, (r.stdout, r.stderr))
                return r.stdout, gh_out.read_text(encoding="utf-8")

            c_doc = commit("docs/note.md", "doc\n")
            c_content = commit("content/AGENTS.md", "agent\n")
            c_spec = commit("specs/ap/ci.md", "spec\n")
            c_root_readme = commit("README.md", "readme\n")
            for label, sha in [
                ("docs", c_doc),
                ("content", c_content),
                ("specs", c_spec),
                ("root_readme", c_root_readme),
            ]:
                with self.subTest(skip=label):
                    out, gh = run_scope(base, sha)
                    self.assertEqual(out.strip(), "skipped test: every changed path is in the no-test set")
                    self.assertIn("run_rust=false", gh)

            # Paths outside no_test or explicitly excluded must run test.
            for label, rel in [
                ("roles_spec", "specs/ap/roles.md"),
                ("questions_spec", "specs/evals/questions.md"),
                ("ap_readme", "crates/ap/README.md"),
                ("deploy_readme", "deploy/README.md"),
                ("evals_readme", "evals/README.md"),
                ("rust_src", "crates/ap/src/lib.rs"),
            ]:
                with self.subTest(run=label):
                    c_next = commit(rel, f"{label}\n")
                    out, gh = run_scope(c_root_readme, c_next)
                    self.assertEqual(out, "")
                    self.assertIn("run_rust=true", gh)
                    c_root_readme = c_next

            # Moving a file from outside no_test into no_test deletes an outside path and must run test.
            c_before_mv = commit("crates/ap/src/moved.rs", "pub fn moved_helper() -> usize { 42 }\n")
            git("mv", "crates/ap/src/moved.rs", "docs/moved.rs")
            git("-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "move crates to docs")
            c_after_mv = git("rev-parse", "HEAD")
            out, gh = run_scope(c_before_mv, c_after_mv)
            self.assertEqual(out, "")
            self.assertIn("run_rust=true", gh)

            # Schedule, missing/zero/unknown base, and failed diff all run test.
            for label, args in [
                ("schedule", (base, c_doc, "schedule", "refs/heads/main")),
                ("empty_base", ("", c_doc, "push", "refs/heads/main")),
                ("zero_base", ("0" * 40, c_doc, "push", "refs/heads/main")),
                ("missing_base", ("1" * 40, c_doc, "push", "refs/heads/main")),
                ("bad_head", (base, "2" * 40, "pull_request", "refs/pull/1/merge")),
            ]:
                with self.subTest(run=label):
                    out, gh = run_scope(*args)
                    self.assertEqual(out, "")
                    self.assertIn("run_rust=true", gh)

            # Train branch takes HEAD^1 as base.
            c_train_skip = commit("content/new.md", "train skip\n")
            out, gh = run_scope("0" * 40, c_train_skip, event="push", ref="refs/heads/train/m1")
            self.assertEqual(out.strip(), "skipped test: every changed path is in the no-test set")
            self.assertIn("run_rust=false", gh)

            c_train_run = commit("crates/ap/src/main.rs", "fn main() {}\n")
            out, gh = run_scope("0" * 40, c_train_run, event="push", ref="refs/heads/train/m1")
            self.assertEqual(out, "")
            self.assertIn("run_rust=true", gh)

    # spec: specs/ap/ci.md#R4
    def test_r4_draft_pull_requests_ready_for_review_and_null_coercion(self):
        self.assertRegex(
            self.text,
            r"(?ms)^on:\n  pull_request:\n    types: \[opened, synchronize, reopened, ready_for_review\]\n",
        )
        job_ifs = {}
        for name in ("python", "lint", "test", "engine", "rust"):
            ifs = [ln.strip() for ln in self.jobs[name] if ln.startswith("    if:")]
            self.assertEqual(len(ifs), 1, f"{name}: {ifs}")
            expr = ifs[0][len("if: ") :]
            if name == "rust":
                self.assertEqual(expr, "always() && github.event.pull_request.draft == false")
            else:
                self.assertEqual(expr, "github.event.pull_request.draft == false")
            job_ifs[name] = expr

        # Draft PR (draft=true): no job runs, including rust.
        for name, expr in job_ifs.items():
            self.assertFalse(eval_gha_job_if(expr, True), f"{name} should not run on draft PR")

        # Ready PR (draft=false, including ready_for_review): all jobs run.
        for name, expr in job_ifs.items():
            self.assertTrue(eval_gha_job_if(expr, False), f"{name} should run on non-draft PR")

        # Push and schedule (draft=null -> coerces to 0 == false -> true): all jobs run.
        for name, expr in job_ifs.items():
            self.assertTrue(eval_gha_job_if(expr, None), f"{name} should run when draft is null")


if __name__ == "__main__":
    unittest.main()
