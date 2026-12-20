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


class _GhaNull:
    """The null of a GitHub Actions expression: falsy, and equal to false, 0 and the empty string."""

    def __bool__(self):
        return False

    def __eq__(self, other):
        return isinstance(other, _GhaNull) or other is None or other is False or other == 0 or other == ""

    def __ne__(self, other):
        return not self.__eq__(other)

    __hash__ = None


def gha_format(template, *args):
    return re.sub(r"\{(\d+)\}", lambda m: str(args[int(m.group(1))]), template)


def gha_eval(expr, ctx):
    """Evaluate the small subset of GitHub Actions expressions the workflow uses (no PyYAML, no network).

    Supports `&&`, `||`, `==`, `!=`, parentheses, quoted strings, `true`/`false`/`null`, `always()`, `format()`
    and dotted contexts looked up in `ctx` (a missing one is null).
    """
    expr = expr.strip()
    if expr.startswith("${{") and expr.endswith("}}"):
        expr = expr[3:-2].strip()
    parts = re.split(r"('(?:[^']|'')*')", expr)
    for i in range(0, len(parts), 2):
        s = parts[i]
        s = s.replace("||", " or ").replace("&&", " and ")
        s = s.replace("always()", "True").replace("format(", "_format(")
        s = re.sub(r"\btrue\b", "True", s)
        s = re.sub(r"\bfalse\b", "False", s)
        s = re.sub(r"\bnull\b", "_NULL", s)
        s = re.sub(r"\b(?:github|needs|inputs|steps)(?:\.[A-Za-z_][\w-]*)+", lambda m: f"_ctx({m.group(0)!r})", s)
        parts[i] = s
    null = _GhaNull()
    return eval(
        "".join(parts),
        {"__builtins__": {}},
        {"_format": gha_format, "_NULL": null, "_ctx": lambda key: ctx.get(key, null)},
    )


def job_steps(job_lines):
    """Split a job's `steps:` block into individual step line lists."""
    steps, current, in_steps = [], None, False
    for line in job_lines:
        if line == "    steps:":
            in_steps = True
            continue
        if not in_steps:
            continue
        if line.startswith("      - "):
            if current is not None:
                steps.append(current)
            current = [line]
        elif current is not None:
            current.append(line)
    if current is not None:
        steps.append(current)
    return steps


def step_script(job_lines, step_name):
    """The `run: |` script of the named step of a job."""
    for step in job_steps(job_lines):
        if f"      - name: {step_name}" == step[0]:
            return "\n".join(line[10:] for line in step[step.index("        run: |") + 1:]) + "\n"
    raise AssertionError(f"missing step {step_name!r}")


def job_if(job_lines):
    return next(line for line in job_lines if line.startswith("    if: "))[len("    if: "):]


def ctx_for(event, *, draft=None, ref="refs/heads/main", sha="a" * 40, pr="7", head=None):
    """The contexts of one kind of run. `draft` is None when the event has no pull request."""
    ctx = {"github.event_name": event, "github.ref": ref, "github.sha": sha}
    if event == "pull_request":
        ctx["github.event.pull_request.draft"] = draft
    if event == "workflow_dispatch":
        ctx["inputs.pull_request"] = pr
        ctx["inputs.head"] = head or sha
    return ctx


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
        self.assertIn("    needs: [scope, engine-tree, python, python-pg, lint, test, engine, engine-pg]", rust_job)
        self.assertIn("TEST_RESULT: ${{ needs.test.result }}", rust_job)
        self.assertIn('expect test "$TEST_RESULT" "$rust_result"', rust_job)
        self.assertIn("PYTHON_PG_RESULT: ${{ needs.python-pg.result }}", rust_job)
        self.assertIn('expect python-pg "$PYTHON_PG_RESULT" "$rust_result"', rust_job)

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
        shutil.copy2(REPO / "ci" / "quarantine.py", repo / "ci" / "quarantine.py")
        (repo / "ci" / "quarantine.json").write_text("[]\n", encoding="utf-8")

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


def extract_test_scope_script(workflow_text):
    """Extract the `run:` shell script from the `scope` job's `id: scope` step."""
    jobs = workflow_jobs(workflow_text)
    test_lines = jobs["scope"]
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
        raise AssertionError("missing `run: |` in `scope` job's `id: scope` step")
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
    def test_content_scope_runs_python_and_shell_checks_once(self):
        python_job = "\n".join(self.jobs["python"])
        self.assertIn("needs.scope.outputs.run_rust == 'true'", python_job)
        self.assertIn("run: ./check python\n", python_job + "\n")

        lint_job = "\n".join(self.jobs["lint"])
        self.assertIn("if: needs.scope.outputs.run_rust == 'false'\n        run: ./check content", lint_job)
        self.assertIn("if: needs.scope.outputs.run_rust == 'true'\n        run: ./check lint", lint_job)
        self.assertEqual(self.text.count("ci/job-inputs.json"), 1)

    # spec: specs/ap/ci.md#R13
    def test_python_job_is_one_job_of_four_processes_without_a_matrix(self):
        python_job = "\n".join(self.jobs["python"])
        self.assertEqual(python_job.count("./check python"), 1)
        self.assertIn("run: ./check python\n", python_job + "\n")
        self.assertNotIn("matrix", python_job)
        self.assertNotIn("shard", python_job)
        self.assertFalse((REPO / "ci" / "python-shards.json").exists())

    # spec: specs/ap/ci.md#R13
    def test_python_pg_job_runs_feed_tests_against_pg17_and_fails_on_skip(self):
        pg_job = "\n".join(self.jobs["python-pg"])
        self.assertIn("needs.scope.outputs.run_rust == 'true'", pg_job)
        self.assertIn("image: pgvector/pgvector:pg17", pg_job)
        self.assertIn("AP_REQUIRE_PG_TESTS: '1'", pg_job)
        self.assertIn("run: ./check python-pg --ci-ephemeral-pg", pg_job)
        self.assertIn("Provision disposable PG17 sentinel", pg_job)
        rust_job = "\n".join(self.jobs["rust"])
        self.assertIn('expect python-pg "$PYTHON_PG_RESULT" skipped', rust_job)
        self.assertIn('expect python-pg "$PYTHON_PG_RESULT" "$rust_result"', rust_job)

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

            def run_scope(base_sha, head_sha, event="push", ref="refs/heads/main"):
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
            for label, b_sha, h_sha in [
                ("docs", base, c_doc),
                ("content", c_doc, c_content),
                ("specs", c_content, c_spec),
                ("root_readme", c_spec, c_root_readme),
            ]:
                with self.subTest(skip=label):
                    out, gh = run_scope(b_sha, h_sha)
                    self.assertEqual(out.strip(), "skipped test: every changed path is in the no-test set")
                    self.assertIn("run_rust=false", gh)
                    self.assertIn("engine_changed=false", gh)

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
                    self.assertIn("engine_changed=false", gh)
                    c_root_readme = c_next

            # Moving a file from outside no_test into no_test deletes an outside path and must run test.
            c_before_mv = commit("crates/ap/src/moved.rs", "pub fn moved_helper() -> usize { 42 }\n")
            git("mv", "crates/ap/src/moved.rs", "docs/moved.rs")
            git("-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "move crates to docs")
            c_after_mv = git("rev-parse", "HEAD")
            out, gh = run_scope(c_before_mv, c_after_mv)
            self.assertEqual(out, "")
            self.assertIn("run_rust=true", gh)

            # Schedule, empty base, and bad head run full lanes without failing.
            for label, args in [
                ("schedule", (base, c_doc, "schedule", "refs/heads/main")),
                ("empty_base", ("", c_doc, "push", "refs/heads/main")),
                ("bad_head", (base, "2" * 40, "push", "refs/heads/main")),
            ]:
                with self.subTest(run=label):
                    out, gh = run_scope(*args)
                    self.assertEqual(out, "")
                    self.assertIn("run_rust=true", gh)
                    self.assertIn("engine_changed=true", gh)

            # R3-MF-2: unreadable zero/missing push BASE_SHA fails closed (exit 1) using deterministic failing gh stub.
            fail_bin = root / "fail_bin"
            fail_bin.mkdir()
            fail_gh = fail_bin / "gh"
            fail_gh.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
            fail_gh.chmod(0o755)
            for label, b_sha in (("zero_base", "0" * 40), ("missing_base", "1" * 40)):
                with self.subTest(fail_closed=label):
                    gh_out = root / "gh.out"
                    env = dict(
                        git_env,
                        PATH=f"{fail_bin}:{git_env['PATH']}",
                        BASE_SHA=b_sha,
                        HEAD_SHA=c_doc,
                        GITHUB_EVENT_NAME="push",
                        GITHUB_REF="refs/heads/main",
                        GITHUB_REPOSITORY="o/r",
                        GITHUB_OUTPUT=str(gh_out),
                    )
                    r = subprocess.run(["bash", "-c", script], cwd=repo, env=env, capture_output=True, text=True)
                    self.assertEqual(r.returncode, 1, (r.stdout, r.stderr))
                    self.assertIn("base_sha_unreadable@", r.stderr)

            c_engine = commit("engine/src/lib.rs", "engine change")
            _, gh = run_scope(c_after_mv, c_engine)
            self.assertIn("run_rust=true", gh)
            self.assertIn("engine_changed=true", gh)

            # Unified push BASE_SHA (R3-MF-2): brand-new train/** branch with before=0 resolves main tip via gh api and forces full lanes.
            fake_bin = root / "bin"
            fake_bin.mkdir()
            fake_gh = fake_bin / "gh"
            fake_gh.write_text(f'#!/bin/sh\necho "{base}"\n', encoding="utf-8")
            fake_gh.chmod(0o755)
            prev_path = git_env["PATH"]
            git_env["PATH"] = f"{fake_bin}:{prev_path}"
            git_env["GITHUB_REPOSITORY"] = "o/r"
            try:
                c_train_skip = commit("content/new.md", "train skip\n")
                out, gh = run_scope("0" * 40, c_train_skip, event="push", ref="refs/heads/train/m1")
                self.assertEqual(out, "")
                self.assertIn("run_rust=true", gh)
                self.assertIn("engine_changed=true", gh)
                self.assertIn(f"base_sha={base}", gh)

                c_train_run = commit("crates/ap/src/main.rs", "fn main() {}\n")
                out, gh = run_scope("0" * 40, c_train_run, event="push", ref="refs/heads/train/m1")
                self.assertEqual(out, "")
                self.assertIn("run_rust=true", gh)
                self.assertIn("engine_changed=true", gh)
            finally:
                git_env["PATH"] = prev_path

    # spec: specs/ap/ci.md#R4
    def test_r4_draft_pull_requests_ready_for_review_and_null_coercion(self):
        self.assertRegex(
            self.text,
            r"(?ms)^on:\n  pull_request:\n    types: \[opened, synchronize, reopened, ready_for_review\]\n",
        )
        scope_if, rust_if = job_if(self.jobs["scope"]), job_if(self.jobs["rust"])
        self.assertEqual(rust_if, f"always() && ({scope_if})")
        for name, lines in self.jobs.items():
            if name in ("scope", "rust"):
                continue
            with self.subTest(job=name):
                self.assertTrue(any("needs:" in line and "scope" in line for line in lines))
                self.assertTrue(any("if:" in line and "needs.scope.outputs.skip == 'false'" in line for line in lines))
        self.assertFalse(eval_gha_draft_eq_false(True))
        self.assertTrue(eval_gha_draft_eq_false(False))
        self.assertTrue(eval_gha_draft_eq_false(None))

    # spec: specs/ap/ci.md#R4
    def test_r4_scope_and_the_aggregate_run_for_ordinary_marked_push_and_schedule_runs_but_not_a_draft(self):
        scope_if, rust_if = job_if(self.jobs["scope"]), job_if(self.jobs["rust"])
        runs = [
            ("ordinary: opened, synchronize, reopened or ready_for_review, not a draft", ctx_for("pull_request", draft=False), True),
            ("a draft's pull_request event", ctx_for("pull_request", draft=True), False),
            ("a dispatched (marked) run", ctx_for("workflow_dispatch"), True),
            ("push to main", ctx_for("push"), True),
            ("push to train/**", ctx_for("push", ref="refs/heads/train/m1"), True),
            ("schedule", ctx_for("schedule"), True),
        ]
        for label, ctx, runs_jobs in runs:
            with self.subTest(run=label):
                self.assertEqual(bool(gha_eval(scope_if, ctx)), runs_jobs)
                self.assertEqual(bool(gha_eval(rust_if, ctx)), runs_jobs)


class WorkflowMarkedRunTest(unittest.TestCase):
    """The marked run (specs/ap/ci.md#R10): a dispatch of rust.yml for a pull request's head, and the shared group."""

    def setUp(self):
        self.text = WORKFLOW.read_text(encoding="utf-8")
        self.jobs = workflow_jobs(self.text)

    def top(self, key):
        lines, active = [], False
        for line in self.text.split("\n"):
            if line == f"{key}:":
                active = True
                continue
            if active:
                if line and not line.startswith(" "):
                    break
                lines.append(line)
        return lines

    # spec: specs/ap/ci.md#R10
    def test_dispatch_trigger_has_two_required_string_inputs_and_the_other_triggers_are_unchanged(self):
        on_block = "\n".join(self.top("on"))
        self.assertRegex(
            on_block,
            r"(?ms)^  workflow_dispatch:\n    inputs:\n"
            r"      pull_request:\n(?:        .*\n)*?        required: true\n(?:        .*\n)*?        type: string\n"
            r"      head:\n(?:        .*\n)*?        required: true\n(?:        .*\n)*?        type: string\n",
        )
        dispatch = re.search(r"(?ms)^  workflow_dispatch:\n(.*?)^  \S", on_block).group(1)
        self.assertEqual(re.findall(r"(?m)^      (\w+):$", dispatch), ["pull_request", "head"])
        self.assertIn("  pull_request:\n    types: [opened, synchronize, reopened, ready_for_review]\n", on_block)
        self.assertIn("  push:\n    branches: [main, 'train/**']\n", on_block)
        self.assertIn("    - cron: '0 3 * * 1'", on_block)
        self.assertNotIn("labeled", on_block)
        perms = "\n".join(self.top("permissions"))
        self.assertIn("pull-requests: read", perms)
        self.assertNotIn("write", perms)

    # spec: specs/ap/ci.md#R10
    def test_scope_checks_out_the_merge_ref_and_every_later_job_the_commit_scope_pinned(self):
        pin = "c" * 40
        checkouts = 0
        for name, lines in self.jobs.items():
            steps = job_steps(lines)
            for i, step in enumerate(steps):
                if not any("uses: actions/checkout@" in ln for ln in step):
                    continue
                checkouts += 1
                ref = next(ln for ln in step if ln.strip().startswith("ref: ")).strip()[len("ref: "):]
                depth = next(ln for ln in step if ln.strip().startswith("fetch-depth: ")).strip()[len("fetch-depth: "):]
                with self.subTest(job=name):
                    self.assertEqual(gha_eval(depth, ctx_for("workflow_dispatch")), 2)
                    self.assertEqual(gha_eval(depth, ctx_for("pull_request", draft=False)), 2)
                    self.assertEqual(gha_eval(depth, ctx_for("push")), 2)
                    self.assertEqual(gha_eval(depth, ctx_for("schedule")), 2)
                    if name == "scope":
                        self.assertEqual(gha_eval(ref, ctx_for("workflow_dispatch", pr="42")), "refs/pull/42/merge")
                        for ctx in (ctx_for("pull_request", draft=False, sha=pin), ctx_for("push", sha=pin), ctx_for("schedule", sha=pin)):
                            self.assertEqual(gha_eval(ref, ctx), pin)
                        continue
                    # later jobs: exactly the commit scope pinned, whatever the event, then verified
                    for event in ("pull_request", "workflow_dispatch", "push", "schedule"):
                        ctx = dict(ctx_for(event, draft=False), **{"needs.scope.outputs.commit": pin})
                        self.assertEqual(gha_eval(ref, ctx), pin, event)
                    self.assertEqual(steps[i + 1][0], "      - name: Verify the pinned commit")
        self.assertEqual(checkouts, 8)

    # spec: specs/ap/ci.md#R10
    def test_scope_outputs_the_commit_it_checked_out_for_every_event_and_later_jobs_fail_on_another(self):
        scope = self.jobs["scope"]
        self.assertIn("      commit: ${{ steps.pin.outputs.commit }}", scope)
        names = [s[0] for s in job_steps(scope)]
        # pinned after the head identity of a dispatched run, before any skip
        self.assertLess(names.index("      - name: Check the head identity of the dispatched run"), names.index("      - name: Pin the checked-out commit"))
        self.assertLess(names.index("      - name: Pin the checked-out commit"), names.index("      - name: Skip when the tree already passed rust"))
        pin_step = next(s for s in job_steps(scope) if "        id: pin" in s)
        self.assertFalse(any(ln.strip().startswith("if:") for ln in pin_step))  # every event, not only dispatch
        pin_script = step_script(scope, "Pin the checked-out commit")
        verify = step_script(self.jobs["python"], "Verify the pinned commit")
        with tempfile.TemporaryDirectory(prefix="pin-commit.") as td:
            root = Path(td)
            repo, empty = root / "repo", root / "empty"
            repo.mkdir()
            empty.mkdir()
            git_env = {"PATH": os.environ["PATH"], "HOME": str(root), "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"}

            def git(*args):
                return subprocess.run(["git", *args], cwd=repo, env=git_env, check=True, capture_output=True, text=True).stdout.strip()

            git("init", "-q", "-b", "main")
            (repo / "a").write_text("1\n")
            git("add", "a")
            git("-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "one")
            one = git("rev-parse", "HEAD")
            (repo / "a").write_text("2\n")
            git("-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qam", "two")
            two = git("rev-parse", "HEAD")
            out = root / "out"
            r = subprocess.run(["bash", "-c", pin_script], cwd=repo, env=dict(git_env, GITHUB_OUTPUT=str(out)), capture_output=True, text=True)
            self.assertEqual((r.returncode, out.read_text()), (0, f"commit={two}\n"))
            r = subprocess.run(["bash", "-c", pin_script], cwd=empty, env=dict(git_env, GITHUB_OUTPUT=str(out)), capture_output=True, text=True)
            self.assertNotEqual(r.returncode, 0)

            def run_verify(pinned):
                return subprocess.run(["bash", "-c", verify], cwd=repo, env=dict(git_env, PINNED_COMMIT=pinned), capture_output=True, text=True)

            self.assertEqual(run_verify(two).returncode, 0)
            for bad in (one, "", "g" * 40, two[:39], "0" * 40):
                with self.subTest(pinned=bad):
                    r = run_verify(bad)
                    self.assertNotEqual(r.returncode, 0)
                    self.assertIn("commit_differs", r.stderr)
        for name in ("engine-tree", "python", "python-pg", "lint", "test", "engine", "engine-pg"):
            self.assertEqual(step_script(self.jobs[name], "Verify the pinned commit"), verify, name)

    # spec: specs/ap/ci.md#R10
    def test_a_dispatched_run_and_the_pull_requests_runs_have_distinct_cancelling_groups(self):
        group = next(ln for ln in self.top("concurrency") if ln.strip().startswith("group: ")).strip()[len("group: "):]
        cancel = next(ln for ln in self.top("concurrency") if ln.strip().startswith("cancel-in-progress: ")).strip()[len("cancel-in-progress: "):]
        head_a = "a" * 40
        pr7 = gha_eval(group, ctx_for("pull_request", draft=False, ref="refs/pull/7/merge"))
        self.assertEqual(pr7, "rust-pr-refs/pull/7/merge")
        self.assertEqual(gha_eval(group, ctx_for("pull_request", draft=True, ref="refs/pull/7/merge")), pr7)
        d7 = gha_eval(group, dict(ctx_for("workflow_dispatch", pr="7", ref="refs/heads/feature"), **{"inputs.head": head_a}))
        self.assertEqual(d7, f"rust-dispatch-7-{head_a}")
        self.assertNotEqual(d7, pr7)
        self.assertNotEqual(gha_eval(group, dict(ctx_for("workflow_dispatch", pr="8", ref="refs/heads/feature"), **{"inputs.head": head_a})), d7)
        for event in ("push", "schedule"):
            self.assertEqual(gha_eval(group, ctx_for(event, sha="c" * 40)), "rust-push-" + "c" * 40)
        for event, expected in (("pull_request", True), ("workflow_dispatch", True), ("push", False), ("schedule", False)):
            self.assertEqual(gha_eval(cancel, ctx_for(event, draft=False)), expected, event)

    # spec: specs/ap/ci.md#R10
    def test_the_inputs_of_a_dispatched_run_are_checked_before_the_checkout(self):
        steps = job_steps(self.jobs["scope"])
        self.assertIn("        if: github.event_name == 'workflow_dispatch'", steps[0])
        self.assertIn("actions/checkout@", steps[1][0])
        script = step_script(self.jobs["scope"], "Check the inputs of a dispatched run")
        head = "a" * 40

        def run(pr, input_head):
            env = dict(os.environ, INPUT_PULL_REQUEST=pr, INPUT_HEAD=input_head)
            return subprocess.run(["bash", "-c", script], env=env, capture_output=True, text=True)

        self.assertEqual(run("7", head).returncode, 0)
        for bad in (("", head), ("0", head), ("07", head), ("7a", head), ("1/../2", head), ("7", ""), ("7", "A" * 40), ("7", "a" * 39), ("7", head + "0")):
            with self.subTest(bad=bad):
                r = run(*bad)
                self.assertNotEqual(r.returncode, 0)
                self.assertIn("dispatch_inputs_invalid", r.stderr)

    # spec: specs/ap/ci.md#R10
    def test_a_dispatched_run_fails_unless_four_heads_are_one_commit(self):
        steps = job_steps(self.jobs["scope"])
        names = [s[0] for s in steps]
        i_id = names.index("      - name: Check the head identity of the dispatched run")
        self.assertIn("actions/checkout@", names[i_id - 2])  # after the checkout of the merge ref
        self.assertEqual(names[i_id - 1], "      - name: Check whether the pull request has conflicts")
        self.assertEqual(steps[i_id + 1][0], "      - name: Pin the checked-out commit")
        self.assertEqual(steps[i_id + 2][0], "      - name: Skip when the tree already passed rust")  # before any skip
        self.assertIn("        if: github.event_name == 'workflow_dispatch'", steps[i_id])
        script = step_script(self.jobs["scope"], "Check the head identity of the dispatched run")
        with tempfile.TemporaryDirectory(prefix="dispatch-identity.") as td:
            root = Path(td)
            repo = root / "repo"
            repo.mkdir()
            (root / "bin").mkdir()
            gh = root / "bin" / "gh"
            gh.write_text(
                '#!/bin/sh\necho "$*" >> "$FAKE_GH_CALLS"\ncase "$FAKE_GH" in\n  fail) exit 1 ;;\n  *) echo "$FAKE_GH" ;;\nesac\n',
                encoding="utf-8",
            )
            gh.chmod(0o755)
            git_env = {"PATH": os.environ["PATH"], "HOME": str(root), "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"}

            def git(*args):
                return subprocess.run(["git", *args], cwd=repo, env=git_env, check=True, capture_output=True, text=True).stdout.strip()

            def commit(rel, body):
                (repo / rel).write_text(body, encoding="utf-8")
                git("add", rel)
                git("-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "c")
                return git("rev-parse", "HEAD")

            git("init", "-q", "-b", "main")
            base = commit("a.txt", "base\n")
            git("checkout", "-q", "-b", "feature")
            old_head = commit("b.txt", "old\n")
            new_head = commit("b.txt", "new\n")
            git("checkout", "-q", "main")
            git("-c", "user.name=t", "-c", "user.email=t@e", "merge", "--no-ff", "-qm", "merge", old_head)  # a stale merge ref
            stale = git("rev-parse", "HEAD")
            git("reset", "-q", "--hard", base)
            git("-c", "user.name=t", "-c", "user.email=t@e", "merge", "--no-ff", "-qm", "merge", new_head)
            fresh = git("rev-parse", "HEAD")
            self.assertEqual(git("rev-parse", "HEAD^2"), new_head)

            def run(*, sha=new_head, pr_head=new_head, pr_mergeable="true", pr_draft="false", input_head=new_head, at=fresh):
                git("checkout", "-q", "--detach", at)
                calls = root / "calls"
                calls.unlink(missing_ok=True)
                fake_resp = "fail" if pr_head == "fail" else f"{pr_head}\t{pr_mergeable}\t{pr_draft}"
                env = dict(
                    os.environ, PATH=f"{root}/bin:" + os.environ["PATH"], FAKE_GH=fake_resp, FAKE_GH_CALLS=str(calls),
                    GITHUB_REPOSITORY="owner/repo", GITHUB_SHA=sha, INPUT_PULL_REQUEST="7", INPUT_HEAD=input_head,
                )
                r = subprocess.run(["bash", "-c", script], cwd=repo, env=env, capture_output=True, text=True)
                if calls.exists():
                    self.assertEqual(
                        calls.read_text().splitlines(),
                        ["api repos/owner/repo/pulls/7 --jq [.head.sha // \"\", (.mergeable | tostring), (.draft | tostring)] | @tsv"],
                    )
                return r

            r = run()
            self.assertEqual((r.returncode, r.stdout, r.stderr), (0, "", ""))
            cases = [
                ("github.sha", dict(sha=old_head), ["github.sha"]),
                ("pull request head read now", dict(pr_head=old_head), ["head of pull request 7"]),
                ("stale merge ref", dict(at=stale), ["second parent of the merge ref"]),
                ("all three", dict(input_head=base, ), ["github.sha", "head of pull request 7", "second parent of the merge ref"]),
            ]
            for label, kw, named in cases:
                with self.subTest(differs=label):
                    r = run(**kw)
                    self.assertNotEqual(r.returncode, 0)
                    lines = r.stderr.splitlines()
                    self.assertEqual(len(lines), len(named), r.stderr)
                    for line, part in zip(lines, named):
                        self.assertTrue(line.startswith("head_differs: "), line)
                        self.assertIn(part, line)
            for bad in ("fail", "", "not-a-sha"):
                with self.subTest(read=bad):
                    r = run(pr_head=bad)
                    self.assertNotEqual(r.returncode, 0)
                    self.assertIn("head_unread", r.stderr)

    # spec: specs/ap/ci.md#R11
    def test_no_skip_applies_to_a_pull_request_a_dispatched_run_or_a_train_candidate(self):
        # the skip of a head that passed (design row C2) is not part of this workflow
        for needle in ("::notice", "::warning", "tested-tree", "tested_tree", "TESTED_TREE", "PR_HEAD_SHA"):
            self.assertNotIn(needle, self.text)
        # Wave 15 allows GITHUB_STEP_SUMMARY strictly inside the non-blocking `scope_shadow` step.
        without_shadow = self.text.split("      - name: Shadow scope resolution (non-blocking)")[0] + (
            self.text.split("      - name: The engine of this tree")[1]
            if "      - name: The engine of this tree" in self.text
            else ""
        )
        self.assertNotIn("GITHUB_STEP_SUMMARY", without_shadow)
        scope = "\n".join(self.jobs["scope"])
        self.assertEqual(scope.count("ci/tree-checked.sh"), 1)
        self.assertIn("          if [[ \"$GITHUB_EVENT_NAME\" == push && \"$GITHUB_REF\" == refs/heads/main ]]; then\n            result=$(bash ci/tree-checked.sh)\n", scope)
        self.assertEqual(self.text.count("tree-checked.sh"), 1)
        self.assertEqual(
            [ln.strip() for ln in self.jobs["scope"] if ln.strip() == "outputs:" or (ln.startswith("      ") and not ln.startswith("       ") and ": ${{ steps." in ln)],
            ["outputs:", "commit: ${{ steps.pin.outputs.commit }}", "skip: ${{ steps.tree-checked.outputs.skip }}",
             "run_rust: ${{ steps.scope.outputs.run_rust }}", "engine_changed: ${{ steps.scope.outputs.engine_changed }}",
             "base_sha: ${{ steps.scope.outputs.base_sha }}",
             "tree: ${{ steps.rule.outputs.tree }}"],
        )

    # spec: specs/ap/ci.md#R10
    def test_the_aggregate_is_one_step_and_fails_without_the_commit_scope_pinned_on_a_run_that_did_not_skip(self):
        steps = job_steps(self.jobs["rust"])
        self.assertEqual([s[0] for s in steps], ["      - name: Require the results decided by scope"])
        require = "\n".join(steps[0])
        self.assertIn("COMMIT: ${{ needs.scope.outputs.commit }}", require)
        self.assertIn('[[ "$COMMIT" =~ ^[0-9a-f]{40}$ ]] || exit 1', require)

    # spec: specs/ap/ci.md#R10
    def test_the_base_of_a_dispatched_run_is_the_first_parent_of_the_merge_commit_not_an_api_read(self):
        self.assertNotIn("--jq .base.sha", self.text)
        self.assertNotIn("steps.base", self.text)
        self.assertEqual(self.text.count("gh api"), 4)  # pr conflict, dispatch head+mergeable+draft, push main tip, dispatch Gate 3 PR body
        base_env = next(ln for ln in self.jobs["scope"] if ln.strip().startswith("BASE_SHA: ")).strip()[len("BASE_SHA: "):]
        pr_ctx = dict(ctx_for("pull_request", draft=False), **{"github.event.pull_request.base.sha": "1" * 40})
        self.assertEqual(gha_eval(base_env, pr_ctx), "1" * 40)
        self.assertEqual(gha_eval(base_env, dict(ctx_for("push"), **{"github.event.before": "2" * 40})), "2" * 40)
        self.assertEqual(gha_eval(base_env, ctx_for("workflow_dispatch")), "")

    # spec: specs/ap/ci.md#R10
    def test_scope_of_a_pull_request_or_dispatched_run_compares_the_first_parent_with_the_merge_commit_and_runs_all_when_unsure(self):
        script = extract_test_scope_script(self.text)
        with tempfile.TemporaryDirectory(prefix="dispatch-scope.") as td:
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

            def commit(rel, body):
                p = repo / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(body, encoding="utf-8")
                git("add", rel)
                git("-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "c")
                return git("rev-parse", "HEAD")

            def merge_of(first, second, tree):
                return git("-c", "user.name=t", "-c", "user.email=t@e", "commit-tree", tree, "-p", first, "-p", second, "-m", "merge")

            git("init", "-q", "-b", "main")
            (repo / "ci").mkdir()
            shutil.copy2(JOB_INPUTS_FILE, repo / "ci" / "job-inputs.json")
            git("add", "ci/job-inputs.json")
            git("-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "init")
            base = git("rev-parse", "HEAD")
            git("checkout", "-q", "-b", "feature")
            code_head = commit("crates/ap/src/lib.rs", "fn a() {}\n")  # the branch head (GITHUB_SHA)
            git("checkout", "-q", "main")
            docs_head = commit("docs/note.md", "doc\n")
            git("checkout", "-q", "--detach", base)
            docs_tree = git("rev-parse", f"{docs_head}^{{tree}}")
            docs_merge = merge_of(base, docs_head, docs_tree)  # first parent base, a docs-only change
            code_tree = git("rev-parse", f"{code_head}^{{tree}}")
            code_merge = merge_of(base, code_head, code_tree)
            empty_merge = merge_of(base, docs_head, git("rev-parse", f"{base}^{{tree}}"))  # same tree as its first parent
            engine_base = commit("engine/x.rs", "x\n")
            engine_merge = merge_of(base, engine_base, git("rev-parse", f"{engine_base}^{{tree}}"))

            def run_scope(event, checked_out, base_sha="", head_sha=code_head):
                git("checkout", "-q", "--detach", checked_out)
                out = root / "gh.out"
                out.unlink(missing_ok=True)
                env = dict(
                    git_env, BASE_SHA=base_sha, HEAD_SHA=head_sha, GITHUB_EVENT_NAME=event,
                    GITHUB_REF="refs/heads/feature", GITHUB_OUTPUT=str(out),
                )
                r = subprocess.run(["bash", "-c", script], cwd=repo, env=env, capture_output=True, text=True)
                self.assertEqual(r.returncode, 0, (r.stdout, r.stderr))
                return out.read_text()

            # The dispatched run compares HEAD^1 with the checked-out merge commit, whatever GITHUB_SHA and BASE_SHA hold.
            for base_sha in ("", "0" * 40, "1" * 40, code_head):
                self.assertIn("run_rust=false", run_scope("workflow_dispatch", docs_merge, base_sha))
            gh = run_scope("workflow_dispatch", code_merge, base)
            self.assertIn("run_rust=true", gh)
            self.assertIn("engine_changed=false", gh)
            self.assertIn("engine_changed=true", run_scope("workflow_dispatch", engine_merge))
            # An empty diff runs the full scope.
            gh = run_scope("workflow_dispatch", empty_merge)
            self.assertIn("run_rust=true", gh)
            self.assertIn("engine_changed=true", gh)
            # No first parent (a failed read of it) runs the full scope.
            git("checkout", "-q", "--detach", base)
            orphan = git("-c", "user.name=t", "-c", "user.email=t@e", "commit-tree", docs_tree, "-m", "root")
            gh = run_scope("workflow_dispatch", orphan)
            self.assertIn("run_rust=true", gh)
            self.assertIn("engine_changed=true", gh)
            # A pull_request run takes the same HEAD^1 base (not the event's base sha), and runs all when it cannot read it.
            for base_sha in ("", "0" * 40, code_head):
                self.assertIn("run_rust=false", run_scope("pull_request", docs_merge, base_sha))
            self.assertIn("run_rust=true", run_scope("pull_request", code_merge, base))
            self.assertIn("engine_changed=true", run_scope("pull_request", engine_merge))
            gh = run_scope("pull_request", empty_merge)
            self.assertIn("run_rust=true", gh)
            self.assertIn("engine_changed=true", gh)
            gh = run_scope("pull_request", orphan)
            self.assertIn("run_rust=true", gh)
            self.assertIn("engine_changed=true", gh)
            # A push keeps GITHUB_SHA and the event's before.
            self.assertIn("run_rust=true", run_scope("push", docs_merge, base, code_head))

    # spec: specs/ap/ci.md#R10
    def test_a_dispatched_run_is_named_for_its_pull_request_and_head_and_other_events_keep_the_default(self):
        line = next(ln for ln in self.text.split("\n") if ln.startswith("run-name: "))[len("run-name: "):]
        head = "a" * 40
        self.assertEqual(gha_eval(line, ctx_for("workflow_dispatch", pr="7", head=head)), f"rust pr 7 {head}")
        for ctx in (ctx_for("pull_request", draft=False), ctx_for("push"), ctx_for("schedule")):
            self.assertEqual(gha_eval(line, ctx), "")  # empty: the service's default name

    # spec: specs/ap/ci.md#R11
    def test_permissions_are_read_only_and_no_secret_or_variable_reaches_any_step(self):
        perms = [ln.strip() for ln in self.top("permissions") if ln.strip()]
        self.assertEqual(sorted(perms), ["actions: read", "checks: read", "contents: read", "pull-requests: read"])
        for needle in ("secrets.", "vars.", "secrets[", "vars["):
            self.assertNotIn(needle, self.text)
        for name, lines in self.jobs.items():
            self.assertFalse(any(ln.strip().startswith("permissions:") for ln in lines), name)
        # the token is handed only to `scope` and `python` (dispatch Gate 3 PR body fetch)
        self.assertEqual([n for n, lines in self.jobs.items() if "github.token" in "\n".join(lines)], ["scope", "python"])

    # spec: specs/ap/ci.md#R4
    def test_the_pull_request_triggers_stay_as_they_were(self):
        on_block = "\n".join(self.top("on"))
        self.assertTrue(on_block.startswith("  pull_request:\n    types: [opened, synchronize, reopened, ready_for_review]\n"))
        self.assertNotIn("branches", on_block.split("  workflow_dispatch:")[0])


if __name__ == "__main__":
    unittest.main()
