"""Tests of ci/test-shards.json, ci/job-inputs.json, the workflows rust.yml and cache.yml, and ./check test --shard."""
import ast
import fnmatch
import hashlib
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
CACHE_WORKFLOW = REPO / ".github" / "workflows" / "cache.yml"
RELEASE_WORKFLOW = REPO / ".github" / "workflows" / "release.yml"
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

    Supports `&&`, `||`, `==`, `!=`, parentheses, quoted strings, `true`/`false`/`null`, `always()`, `format()`,
    `startsWith()` and dotted contexts looked up in `ctx` (a missing one is null).
    """
    expr = expr.strip()
    if expr.startswith("${{") and expr.endswith("}}"):
        expr = expr[3:-2].strip()
    parts = re.split(r"('(?:[^']|'')*')", expr)
    for i in range(0, len(parts), 2):
        s = parts[i]
        s = s.replace("||", " or ").replace("&&", " and ")
        s = s.replace("always()", "True").replace("format(", "_format(").replace("startsWith(", "_starts(")
        s = re.sub(r"\btrue\b", "True", s)
        s = re.sub(r"\bfalse\b", "False", s)
        s = re.sub(r"\bnull\b", "_NULL", s)
        s = re.sub(r"\b(?:github|needs|inputs|steps)(?:\.[A-Za-z_][\w-]*)+", lambda m: f"_ctx({m.group(0)!r})", s)
        parts[i] = s
    null = _GhaNull()
    return eval(
        "".join(parts),
        {"__builtins__": {}},
        {"_format": gha_format, "_starts": str.startswith, "_NULL": null, "_ctx": lambda key: ctx.get(key, null)},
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


def ctx_for(event, *, draft=None, ref="refs/heads/main", sha="a" * 40):
    """The contexts of one kind of run. `draft` is None when the event has no pull request."""
    ctx = {"github.event_name": event, "github.ref": ref, "github.sha": sha}
    if event == "pull_request":
        ctx["github.event.pull_request.draft"] = draft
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
Path(f"{log_path}.threads").write_text(os.environ.get("RUST_TEST_THREADS", "unset"), encoding="utf-8")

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
        self.assertIn("    needs: [scope, engine-tree, python, python-pg, lint, test, engine, engine-pg, release]", rust_job)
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

        for py in ("test_lesson_replay.py", "test_intake_suite.py", "test_interview_settle.py", "test_question_set.py"):
            (repo / "ci" / py).write_text(
                "import os, unittest\n"
                "class T(unittest.TestCase):\n"
                "    def test_ok(self):\n"
                "        with open(os.environ['FAKE_STEPS_LOG'], 'a') as f:\n"
                f"            f.write('{py}\\n')\n",
                encoding="utf-8",
            )

    def run_check(self, *args, extra=None):
        self.cargo_log.unlink(missing_ok=True)
        self.steps_log.unlink(missing_ok=True)
        env = {
            "PATH": f"{self.bin}:{os.environ.get('PATH', '/usr/bin:/bin')}",
            "HOME": str(self.root),
            "TMPDIR": str(self.root),
            "HOST_CARGO_LOCK": str(self.root / "absent.lock"),
            "FAKE_CARGO_LOG": str(self.cargo_log),
            "FAKE_STEPS_LOG": str(self.steps_log),
            **(extra or {}),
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
    def test_only_the_shard_run_in_ci_gets_eight_test_threads(self):
        cases = [
            ("run", {"CI": "true"}, "8"),
            ("run", {"CI": "true", "RUST_TEST_THREADS": "3"}, "3"),
            ("run", {}, "unset"),
            ("unit-run", {"CI": "true"}, "unset"),
            ("check", {"CI": "true"}, "unset"),
        ]
        for shard, extra, expected in cases:
            with self.subTest(shard=shard, extra=extra):
                res, _, _ = self.run_check("test", "--shard", shard, extra=extra)
                self.assertEqual(res.returncode, 0, res.stderr)
                self.assertEqual(Path(f"{self.cargo_log}.threads").read_text(encoding="utf-8"), expected)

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
                "test_interview_settle.py",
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
        self.assertEqual(cfg["no_test_exclude"], ["specs/ap/roles.md", "specs/evals/questions.md", "content/skills/interview/**"])

        for yes in [
            "docs/designs/drive-ultra-consolidation.md",
            "docs/a.md",
            "content/AGENTS.md",
            "content/README.md",
            "content/skills/lead/SKILL.md",
            "specs/ap/ci.md",
            "specs/ap/review.md",
            "README.md",
        ]:
            with self.subTest(included=yes):
                self.assertTrue(in_no_test_set(yes, cfg))

        for no in [
            "specs/ap/roles.md",
            "specs/evals/questions.md",
            "content/skills/interview/scripts/interview",
            "content/skills/interview/assets/fields.json",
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
        self.assertEqual(after_build, ["test_lesson_replay.py", "test_intake_suite.py", "test_interview_settle.py", "test_question_set.py"])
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
                'BAD = ROOT / "specs" / "ap" / "review.md"\n',
                encoding="utf-8",
            )
            py_hits = {p for _, _, p in scan_python_path_joins(py_bad, tmp) if in_no_test_set(p, cfg)}
            self.assertEqual(py_hits, {"specs/ap/review.md"})


class WorkflowDraftAndScopeTest(unittest.TestCase):
    """Tests of .github/workflows/rust.yml against R3 (the scope rule), R4 (drafts), R5 (the aggregate) and R6 (the train)."""

    def setUp(self):
        self.text = WORKFLOW.read_text(encoding="utf-8")
        self.jobs = workflow_jobs(self.text)

    # spec: specs/ap/ci.md#R3
    def test_content_scope_runs_python_and_shell_checks_once(self):
        python_job = "\n".join(self.jobs["python"])
        self.assertIn("    if: needs.scope.result == 'success'", python_job)
        self.assertIn("run: ./check python --part ${{ matrix.part }}/2\n", python_job + "\n")
        self.assertIn("if: needs.scope.outputs.run_rust == 'true' && matrix.part == 1", python_job)

        lint_job = "\n".join(self.jobs["lint"])
        self.assertIn("if: needs.scope.outputs.run_rust == 'false'\n        run: ./check shell --jobs 4\n", lint_job)
        self.assertIn("if: needs.scope.outputs.run_rust == 'true'\n        run: ./check lint", lint_job)
        self.assertEqual(self.text.count("ci/job-inputs.json"), 1)

    # spec: specs/ap/ci.md#R13
    def test_python_job_is_a_two_part_matrix_with_gated_ontology_step(self):
        python_job = "\n".join(self.jobs["python"])
        self.assertEqual(python_job.count("./check python"), 1)
        self.assertIn("    strategy:\n      fail-fast: false\n      matrix:\n        part: [1, 2]", python_job)
        self.assertIn("    if: needs.scope.result == 'success'", python_job)
        self.assertIn("run: ./check python --part ${{ matrix.part }}/2\n", python_job + "\n")
        self.assertIn("if: needs.scope.outputs.run_rust == 'true' && matrix.part == 1", python_job)
        self.assertFalse((REPO / "ci" / "python-shards.json").exists())
        rust_job = "\n".join(self.jobs["rust"])
        self.assertIn('expect python "$PYTHON_RESULT" success', rust_job)

    # spec: specs/ap/ci.md#R13
    def test_python_pg_job_runs_feed_tests_against_pg17_and_fails_on_skip(self):
        pg_job = "\n".join(self.jobs["python-pg"])
        self.assertIn("needs.scope.outputs.run_rust == 'true'", pg_job)
        self.assertIn("image: pgvector/pgvector:pg17", pg_job)
        self.assertIn("AP_REQUIRE_PG_TESTS: '1'", pg_job)
        self.assertIn("run: ./check python-pg --ci-ephemeral-pg", pg_job)
        self.assertIn("Provision disposable PG17 sentinel", pg_job)
        rust_job = "\n".join(self.jobs["rust"])
        self.assertIn('expect python-pg "$PYTHON_PG_RESULT" "$rust_result"', rust_job)

    # spec: specs/ap/ci.md#R3
    # spec: specs/ap/ci.md#R6
    def test_every_event_compares_the_checked_out_commit_with_its_first_parent(self):
        script = extract_test_scope_script(self.text)
        with tempfile.TemporaryDirectory(prefix="r3-scope-test.") as td:
            root = Path(td)
            repo, bin_dir = root / "repo", root / "bin"
            repo.mkdir()
            bin_dir.mkdir()
            # The rule needs no call of the hosting service: it would fail here.
            (bin_dir / "gh").write_text("#!/bin/sh\necho 'gh was called' >&2\nexit 1\n", encoding="utf-8")
            (bin_dir / "gh").chmod(0o755)
            git_env = {
                "PATH": f"{bin_dir}:{os.environ.get('PATH', '/usr/bin:/bin')}",
                "HOME": str(root),
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_GLOBAL": "/dev/null",
            }

            def git(*args, cwd=repo):
                return subprocess.run(
                    ["git", "-c", "user.name=t", "-c", "user.email=t@e", *args],
                    cwd=cwd, env=git_env, check=True, capture_output=True, text=True,
                ).stdout.strip()

            def change(parent, *paths):
                """A merge commit on `parent` that brings a branch changing `paths`, as a pull request or a train has it."""
                git("checkout", "-q", "--detach", parent)
                for rel in paths:
                    (repo / rel).parent.mkdir(parents=True, exist_ok=True)
                    (repo / rel).write_text(f"{rel} {parent}\n", encoding="utf-8")
                    git("add", rel)
                    git("commit", "-qm", rel)
                head = git("rev-parse", "HEAD")
                return git("commit-tree", f"{head}^{{tree}}", "-p", parent, "-p", head, "-m", "merge")

            def scope(event, checked_out, ref="refs/heads/train/m", trunk=None):
                """The step on a checkout of depth 2 of one commit, as actions/checkout makes it."""
                shutil.rmtree(root / "co", ignore_errors=True)
                (root / "co").mkdir()
                git("init", "-q", cwd=root / "co")
                git("remote", "add", "origin", f"file://{repo}", cwd=root / "co")
                git("update-ref", "refs/heads/main", trunk or tip)
                git("fetch", "-q", "--depth=2", f"file://{repo}", checked_out, cwd=root / "co")
                git("checkout", "-q", "--detach", "FETCH_HEAD", cwd=root / "co")
                out = root / "gh.out"
                out.unlink(missing_ok=True)
                env = dict(git_env, GITHUB_EVENT_NAME=event, GITHUB_REF=ref, GITHUB_OUTPUT=str(out))
                r = subprocess.run(["bash", "-c", script], cwd=root / "co", env=env, capture_output=True, text=True)
                self.assertEqual((r.returncode, "gh was called" in r.stderr), (0, False), (r.stdout, r.stderr))
                self.assertEqual(r.stdout, out.read_text(encoding="utf-8"))
                return dict(line.split("=", 1) for line in r.stdout.splitlines())

            def answer(run_rust, engine_changed, base):
                return {"run_rust": run_rust, "engine_changed": engine_changed, "base_sha": base}

            git("init", "-q", "-b", "main")
            git("config", "uploadpack.allowAnySHA1InWant", "true")
            (repo / "ci").mkdir()
            shutil.copy2(JOB_INPUTS_FILE, repo / "ci" / "job-inputs.json")
            (repo / "crates").mkdir()
            (repo / "crates" / "moved.rs").write_text("pub fn moved_helper() -> usize { 42 }\n", encoding="utf-8")
            git("add", ".")
            git("commit", "-qm", "init")
            # The trunk moved by an engine change before each change below: only the first parent is compared.
            tip = change(git("rev-parse", "HEAD"), "engine/earlier.rs")
            git("checkout", "-q", "--detach", tip)

            light, plain, engine = ("false", "false"), ("true", "false"), ("true", "true")
            cases = [
                (("docs/note.md",), light),
                (("content/AGENTS.md",), light),
                (("specs/ap/ci.md", "docs/note.md", "README.md"), light),
                (("specs/ap/roles.md",), plain),
                (("specs/evals/questions.md",), plain),
                (("crates/ap/README.md",), plain),
                (("deploy/README.md",), plain),
                (("docs/note.md", "crates/ap/src/lib.rs"), plain),
                (("ontology/work.schema.json",), plain),
                (("engineering/x.rs",), plain),
                (("engine/src/lib.rs",), engine),
                (("docs/note.md", "engine/src/lib.rs"), engine),
            ]
            for paths, flags in cases:
                commit = change(tip, *paths)
                # A pull request's run and a push (a train's candidate, or the trunk's cache run) follow the same rule.
                for event in ("pull_request", "push"):
                    with self.subTest(event=event, paths=paths):
                        self.assertEqual(scope(event, commit), answer(*flags, tip))

            # A rename counts with both paths, so a file moved into docs/ is a change outside it.
            git("checkout", "-q", "--detach", tip)
            (repo / "docs").mkdir(exist_ok=True)
            git("mv", "crates/moved.rs", "docs/moved.rs")
            git("commit", "-qm", "move")
            moved = git("rev-parse", "HEAD")
            moved = git("commit-tree", f"{moved}^{{tree}}", "-p", tip, "-p", moved, "-m", "merge")
            self.assertEqual(scope("push", moved), answer("true", "false", tip))

            # A pushed commit of another form than a merge on the trunk's tip could hide what its first parent brought,
            # so it runs every job and its gates compare with the trunk.
            hidden = change(tip, "engine/src/lib.rs")
            stacked = change(hidden, "docs/note.md")
            git("checkout", "-q", "--detach", hidden)
            (repo / "docs").mkdir(exist_ok=True)
            (repo / "docs" / "late.md").write_text("late\n", encoding="utf-8")
            git("add", "docs/late.md")
            git("commit", "-qm", "linear")
            linear = git("rev-parse", "HEAD")
            back = git("commit-tree", f"{stacked}^{{tree}}", "-p", hidden, "-p", tip, "-m", "back-merge")
            three = git("commit-tree", f"{moved}^{{tree}}", "-p", tip, "-p", moved, "-p", hidden, "-m", "octopus")
            for name, commit in (("stacked", stacked), ("linear", linear), ("back-merge", back), ("three parents", three)):
                with self.subTest(form=name):
                    self.assertEqual(scope("push", commit), answer("true", "true", tip))
            note = change(tip, "docs/note.md")
            with self.subTest(form="the trunk moved"):
                self.assertEqual(scope("push", note, trunk=hidden), answer("true", "true", hidden))
            # The trunk's own run fills the caches, whatever its last commit shows.
            with self.subTest(form="cache run"):
                self.assertEqual(scope("push", note, ref="refs/heads/main", trunk=note), answer("true", "true", tip))

            # Only the schedule and the manual run are full whatever changed.
            docs = change(tip, "docs/note.md")
            for event in ("schedule", "workflow_dispatch"):
                with self.subTest(event=event):
                    self.assertEqual(scope(event, docs), answer("true", "true", ""))

            # A comparison that is empty, impossible or unread runs every job.
            empty = git("commit-tree", f"{tip}^{{tree}}", "-p", tip, "-m", "empty")
            root_commit = git("commit-tree", f"{docs}^{{tree}}", "-m", "root")
            self.assertEqual(scope("pull_request", empty), answer("true", "true", tip))
            self.assertEqual(scope("pull_request", root_commit), answer("true", "true", ""))
            git("checkout", "-q", "--detach", tip)
            (repo / "ci" / "job-inputs.json").write_text("{", encoding="utf-8")
            git("commit", "-qam", "broken")
            broken = git("rev-parse", "HEAD")
            self.assertEqual(scope("push", change(broken, "docs/note.md"), trunk=broken), answer("true", "true", broken))

    # spec: specs/ap/ci.md#R20
    def test_scope_reads_job_inputs_from_base_not_from_the_change(self):
        # Fails before: scope opened ci/job-inputs.json from the checked-out change, so a PR adding
        # crates/** and ci/** to its own no_test skipped every Rust job.
        script = extract_test_scope_script(self.text)
        with tempfile.TemporaryDirectory(prefix="r20-scope-base-test.") as td:
            root = Path(td)
            repo, bin_dir = root / "repo", root / "bin"
            repo.mkdir()
            bin_dir.mkdir()
            (bin_dir / "gh").write_text("#!/bin/sh\necho 'gh was called' >&2\nexit 1\n", encoding="utf-8")
            (bin_dir / "gh").chmod(0o755)
            git_env = {
                "PATH": f"{bin_dir}:{os.environ.get('PATH', '/usr/bin:/bin')}",
                "HOME": str(root),
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_GLOBAL": "/dev/null",
            }

            def git(*args, cwd=repo):
                return subprocess.run(
                    ["git", "-c", "user.name=t", "-c", "user.email=t@e", *args],
                    cwd=cwd, env=git_env, check=True, capture_output=True, text=True,
                ).stdout.strip()

            def scope(checked_out):
                shutil.rmtree(root / "co", ignore_errors=True)
                (root / "co").mkdir()
                git("init", "-q", cwd=root / "co")
                git("fetch", "-q", "--depth=2", f"file://{repo}", checked_out, cwd=root / "co")
                git("checkout", "-q", "--detach", "FETCH_HEAD", cwd=root / "co")
                out = root / "gh.out"
                out.unlink(missing_ok=True)
                env = dict(git_env, GITHUB_EVENT_NAME="pull_request", GITHUB_REF="refs/pull/1/merge", GITHUB_OUTPUT=str(out))
                r = subprocess.run(["bash", "-c", script], cwd=root / "co", env=env, capture_output=True, text=True)
                self.assertEqual((r.returncode, "gh was called" in r.stderr), (0, False), (r.stdout, r.stderr))
                return dict(line.split("=", 1) for line in r.stdout.splitlines())

            git("init", "-q", "-b", "main")
            git("config", "uploadpack.allowAnySHA1InWant", "true")
            (repo / "ci").mkdir()
            shutil.copy2(JOB_INPUTS_FILE, repo / "ci" / "job-inputs.json")
            (repo / "crates").mkdir()
            (repo / "crates" / "lib.rs").write_text("pub fn x() -> u32 { 1 }\n", encoding="utf-8")
            git("add", ".")
            git("commit", "-qm", "base")
            base = git("rev-parse", "HEAD")

            # Change widens its own ci/job-inputs.json to skip crates/** and ci/**.
            git("checkout", "-q", "--detach", base)
            tampered = json.loads(JOB_INPUTS_FILE.read_text(encoding="utf-8"))
            tampered["no_test"] = [*tampered["no_test"], "crates/**", "ci/**"]
            (repo / "ci" / "job-inputs.json").write_text(json.dumps(tampered) + "\n", encoding="utf-8")
            (repo / "crates" / "lib.rs").write_text("pub fn x() -> u32 { 2 }\n", encoding="utf-8")
            git("commit", "-qam", "tamper")
            head = git("rev-parse", "HEAD")
            merge = git("commit-tree", f"{head}^{{tree}}", "-p", base, "-p", head, "-m", "merge")
            self.assertEqual(scope(merge), {"run_rust": "true", "engine_changed": "false", "base_sha": base})

            # Unreadable (absent) base ci/job-inputs.json runs every job.
            git("checkout", "-q", "--detach", base)
            git("rm", "-q", "ci/job-inputs.json")
            git("commit", "-qm", "no-list-base")
            no_list_base = git("rev-parse", "HEAD")
            (repo / "docs").mkdir(exist_ok=True)
            (repo / "docs" / "note.md").write_text("note\n", encoding="utf-8")
            git("add", "docs/note.md")
            git("commit", "-qm", "doc-only")
            doc_head = git("rev-parse", "HEAD")
            doc_merge = git("commit-tree", f"{doc_head}^{{tree}}", "-p", no_list_base, "-p", doc_head, "-m", "merge")
            self.assertEqual(scope(doc_merge), {"run_rust": "true", "engine_changed": "true", "base_sha": no_list_base})

    # spec: specs/ap/ci.md#R4
    def test_r4_every_pushed_head_gets_one_run_whether_or_not_its_pull_request_is_a_draft(self):
        # The draft state is read nowhere, and the ready mark is no trigger, so it starts no second run.
        for needle in ("pull_request.draft", "ready_for_review"):
            self.assertNotIn(needle, self.text)
        self.assertFalse(any(line.startswith("    if: ") for line in self.jobs["scope"]))
        self.assertEqual(job_if(self.jobs["rust"]), "always()")
        for name, lines in self.jobs.items():
            if name in ("scope", "rust", "release"):
                continue
            with self.subTest(job=name):
                self.assertTrue(any("needs:" in line and "scope" in line for line in lines))
                if name == "python":
                    self.assertEqual(job_if(lines), "needs.scope.result == 'success'")
                else:
                    self.assertRegex(job_if(lines), r"needs\.scope\.outputs\.(run_rust|engine_changed) == 'true'|always\(\)")

    # spec: specs/ap/ci.md#R5
    def test_r5_aggregate_requires_exact_scope_results(self):
        rust = self.jobs["rust"]
        self.assertIn("    name: rust", rust)
        self.assertIn("    needs: [scope, engine-tree, python, python-pg, lint, test, engine, engine-pg, release]", rust)
        self.assertEqual([s[0] for s in job_steps(rust)], ["      - name: Require the results decided by scope"])
        self.assertIn("          COMMIT: ${{ needs.scope.outputs.commit }}", rust)
        script = step_script(rust, "Require the results decided by scope")
        jobs = ("SCOPE", "ENGINE_TREE", "PYTHON", "PYTHON_PG", "LINT", "TEST", "ENGINE", "ENGINE_PG", "RELEASE")
        light = ("success", "skipped", "success", "skipped", "success", "skipped", "skipped", "skipped")
        plain = ("success", "success", "success", "success", "success", "success", "skipped", "skipped")
        full = ("success",) * 8
        scenarios = [
            (*flags, train, (*results, release))
            for train, release in (("false", "skipped"), ("true", "success"))
            for flags, results in ((("false", "false"), light), (("true", "false"), plain), (("true", "true"), full))
        ]
        for run_rust, engine_changed, train, results in scenarios:
            env = dict(os.environ, RUN_RUST=run_rust, ENGINE_CHANGED=engine_changed, TRAIN=train, COMMIT="3" * 40)
            env.update({job + "_RESULT": result for job, result in zip(jobs, results)})

            def run(overrides):
                return subprocess.run(["bash", "-c", script], env=dict(env, **overrides), capture_output=True, text=True)

            self.assertEqual(run({}).returncode, 0)
            for job, expected in zip(jobs, results):
                for wrong in {"success", "skipped", "failure", "cancelled", ""} - {expected}:
                    with self.subTest(run_rust=run_rust, engine_changed=engine_changed, train=train, job=job, result=wrong):
                        self.assertNotEqual(run({job + "_RESULT": wrong}).returncode, 0)
            for missing in ({"RUN_RUST": ""}, {"ENGINE_CHANGED": ""}, {"TRAIN": ""}, {"COMMIT": ""}, {"COMMIT": "3" * 39}, {"COMMIT": "G" * 40}):
                self.assertNotEqual(run(missing).returncode, 0, missing)


class WorkflowRunTest(unittest.TestCase):
    """What starts a run, the commit it pins, its base and its group (specs/ap/ci.md R1, R4, R10, R11)."""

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

    # spec: specs/ap/ci.md#R4
    # spec: specs/ap/ci.md#R10
    def test_the_triggers_are_those_of_the_page_and_the_manual_run_takes_no_input(self):
        self.assertEqual(
            [line.strip() for line in self.top("on") if not line.strip().startswith("#")],
            ["pull_request:", "types: [opened, synchronize, reopened]", "workflow_dispatch:",
             "push:", "branches: ['train/**']", "workflow_call:", "schedule:", "- cron: '0 3 * * 1'"],
        )

    # spec: specs/ap/ci.md#R1
    def test_the_trunk_runs_only_when_an_input_of_the_cache_keys_landed(self):
        cache = CACHE_WORKFLOW.read_text(encoding="utf-8")
        trigger = cache[cache.index("\non:\n") + 1:cache.index("permissions:\n")]
        paths = [line.strip()[2:].strip("'") for line in trigger.splitlines() if line.startswith("      - ")]
        self.assertEqual(
            trigger,
            "on:\n  push:\n    branches: [main]\n    paths:\n"
            + "".join(f"      - '{p}'\n" if "*" in p else f"      - {p}\n" for p in paths),
        )
        self.assertEqual(
            paths,
            ["Cargo.lock", "rust-toolchain.toml", "**/Cargo.toml", ".cargo/**", "engine/**", ".github/workflows/rust.yml"],
        )
        # The files the Rust cache's key is made of: none is outside the list.
        tracked = subprocess.run(["git", "ls-files"], cwd=REPO, check=True, capture_output=True, text=True).stdout.split("\n")
        key_files = [
            p for p in tracked
            if posixpath.basename(p) in ("Cargo.lock", "Cargo.toml", "rust-toolchain", "rust-toolchain.toml")
            or posixpath.basename(posixpath.dirname(p)) == ".cargo"
        ]
        self.assertIn("crates/ap/Cargo.toml", key_files)
        for p in key_files:
            self.assertTrue(any(fnmatch.fnmatchcase(p, pat.replace("**/", "*")) for pat in paths), p)
        # It is the same workflow, called with the same rights; a called run may not have more than its caller.
        self.assertEqual(cache[cache.index("\njobs:\n"):], "\njobs:\n  cache:\n    uses: ./.github/workflows/rust.yml\n")
        self.assertIn("permissions:\n" + "\n".join(line for line in self.top("permissions")) + "\nconcurrency:\n", cache)
        # Only the trunk's runs save the Rust caches that every other branch reads.
        self.assertEqual(self.text.count("save-if: ${{ github.ref == 'refs/heads/main' }}"), self.text.count("Swatinem/rust-cache@"))

    # spec: specs/ap/ci.md#R10
    def test_scope_checks_out_the_commit_of_the_event_and_every_later_job_the_commit_scope_pinned(self):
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
                        for event in ("pull_request", "workflow_dispatch", "push", "schedule"):
                            self.assertEqual(gha_eval(ref, ctx_for(event, sha=pin)), pin, event)
                        continue
                    # later jobs: exactly the commit scope pinned, whatever the event, then verified
                    for event in ("pull_request", "workflow_dispatch", "push", "schedule"):
                        ctx = dict(ctx_for(event, draft=False), **{"needs.scope.outputs.commit": pin})
                        self.assertEqual(gha_eval(ref, ctx), pin, event)
                    self.assertEqual(steps[i + 1][0], "      - name: Verify the pinned commit")
        self.assertEqual(checkouts, 9)

    # spec: specs/ap/ci.md#R10
    def test_scope_outputs_the_commit_it_checked_out_for_every_event_and_later_jobs_fail_on_another(self):
        scope = self.jobs["scope"]
        self.assertIn("      commit: ${{ steps.pin.outputs.commit }}", scope)
        names = [s[0] for s in job_steps(scope)]
        # pinned after the conflict check of a pull request
        self.assertLess(names.index("      - name: Check whether the pull request has conflicts"), names.index("      - name: Pin the checked-out commit"))
        pin_step = next(s for s in job_steps(scope) if "        id: pin" in s)
        self.assertFalse(any(ln.strip().startswith("if:") for ln in pin_step))  # every event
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
        for name in ("engine-tree", "python", "python-pg", "lint", "test", "engine", "engine-pg", "release"):
            self.assertEqual(step_script(self.jobs[name], "Verify the pinned commit"), verify, name)

    # spec: specs/ap/ci.md#R10
    def test_only_the_runs_of_one_pull_request_cancel_each_other(self):
        group = next(ln for ln in self.top("concurrency") if ln.strip().startswith("group: ")).strip()[len("group: "):]
        cancel = next(ln for ln in self.top("concurrency") if ln.strip().startswith("cancel-in-progress: ")).strip()[len("cancel-in-progress: "):]
        for draft in (True, False):
            pr7 = gha_eval(group, ctx_for("pull_request", draft=draft, ref="refs/pull/7/merge"))
            self.assertEqual(pr7, "rust-pr-refs/pull/7/merge")
        for event in ("workflow_dispatch", "push", "schedule"):
            self.assertEqual(gha_eval(group, ctx_for(event, sha="c" * 40)), "rust-push-" + "c" * 40)
        for event, expected in (("pull_request", True), ("workflow_dispatch", False), ("push", False), ("schedule", False)):
            self.assertEqual(gha_eval(cancel, ctx_for(event, draft=False)), expected, event)

    # spec: specs/ap/ci.md#R1
    # spec: specs/ap/ci.md#R3
    def test_no_run_skips_by_an_earlier_check_and_no_base_is_read_from_the_event(self):
        self.assertEqual(
            [ln.strip() for ln in self.jobs["scope"] if ln.startswith("      ") and not ln.startswith("       ") and ": ${{ steps." in ln],
            ["commit: ${{ steps.pin.outputs.commit }}",
             "run_rust: ${{ steps.scope.outputs.run_rust }}", "engine_changed: ${{ steps.scope.outputs.engine_changed }}",
             "base_sha: ${{ steps.scope.outputs.base_sha }}",
             "tree: ${{ steps.rule.outputs.tree }}"],
        )
        for needle in ("github.event.before", ".base.sha", "check-runs", "GITHUB_STEP_SUMMARY", "outputs.skip"):
            self.assertNotIn(needle, self.text)
        self.assertEqual(self.text.count("gh api"), 1)  # the conflict check of a pull request
        self.assertEqual(self.text.count("git fetch"), 1)  # the base of the job python, when its checkout lacks it

    # spec: specs/ap/ci.md#R17
    def test_only_a_train_builds_a_release_and_from_no_cache(self):
        release = self.jobs["release"]
        train = "refs/heads/train/act-rq-1"
        aggregate = next(ln for ln in self.jobs["rust"] if ln.startswith("          TRAIN: ")).split(": ", 1)[1]
        for event, ref, expected in (
            ("push", train, True),
            ("push", "refs/heads/main", False),  # cache.yml calls this workflow there
            ("push", "refs/heads/not/train/x", False),
            ("pull_request", train, False),
            ("workflow_dispatch", train, False),
            ("schedule", "refs/heads/main", False),
        ):
            for expression in (job_if(release), aggregate):
                self.assertIs(gha_eval(expression, ctx_for(event, ref=ref)), expected, (event, ref))
        text = "\n".join(release)
        self.assertNotIn("cache", text.replace("no cache", "").lower())
        self.assertIn("    runs-on: ubuntu-24.04", release)
        uses = [ln.split("uses: ")[1].split("@")[0] for ln in release if "uses: " in ln]
        self.assertEqual(uses, ["actions/checkout", "actions/upload-artifact"])
        self.assertIn("          compression-level: 0", release)
        self.assertIn("          name: release", release)

    # spec: specs/ap/ci.md#R17
    def test_the_release_holds_the_binaries_of_the_commit_and_a_manifest_that_names_them(self):
        script = step_script(self.jobs["release"], "Build the release")
        with tempfile.TemporaryDirectory(prefix="release.") as td:
            root = Path(td)
            repo, bin_dir, temp = root / "repo", root / "bin", root / "temp"
            for d in (repo / "engine", bin_dir, temp):
                d.mkdir(parents=True)
            # A build writes a program that names what the step told it; the build of ap needs the engine before it.
            (bin_dir / "cargo").write_text(
                "#!/bin/sh\nset -eu\necho \"$(basename \"$PWD\"): $*\" >> \"$LOG\"\nmkdir -p \"$CARGO_TARGET_DIR/release\"\n"
                "for name; do :; done\nid=${ONT_TREE_ID:-}\n"
                'if [ "$name" = ap ]; then "$ONT_BIN" --version > /dev/null; id=${WRONG:-$(git rev-parse HEAD)}; fi\n'
                'printf \'#!/bin/sh\\necho "%s 0.1.0 %s"\\n\' "$name" "$id" > "$CARGO_TARGET_DIR/release/$name"\n'
                'chmod +x "$CARGO_TARGET_DIR/release/$name"\n',
                encoding="utf-8",
            )
            (bin_dir / "rustc").write_text("#!/bin/sh\necho 'rustc 1.0.0'\n", encoding="utf-8")
            for tool in ("cargo", "rustc"):
                (bin_dir / tool).chmod(0o755)
            env = {
                "PATH": f"{bin_dir}:{os.environ['PATH']}", "HOME": str(root), "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_GLOBAL": "/dev/null", "RUNNER_TEMP": str(temp), "GITHUB_RUN_ID": "7001", "LOG": str(root / "log"),
            }

            def git(*args):
                return subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@e", *args], cwd=repo, env=env,
                                      check=True, capture_output=True, text=True).stdout.strip()

            git("init", "-q")
            (repo / "engine" / "a").write_text("1\n")
            git("add", ".")
            git("commit", "-qm", "one")
            r = subprocess.run(["bash", "-c", script], cwd=repo, env=env, capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual((root / "log").read_text().splitlines(), [
                "engine: build --locked --release -p ont",
                "engine: build --locked --release -p ont-pg --bin ont-pg-corpus",
                "repo: build --locked --release -p ap",
            ])
            names = ("ap", "ont", "ont-pg-corpus")
            self.assertEqual(sorted(p.name for p in (temp / "release").iterdir()), sorted((*names, "manifest.json")))
            digests = {n: hashlib.sha256((temp / "release" / n).read_bytes()).hexdigest() for n in names}
            self.assertEqual(json.loads((temp / "release" / "manifest.json").read_text()), {
                "schema": 1, "commit": git("rev-parse", "HEAD"), "engine_tree": git("rev-parse", "HEAD:engine"),
                "toolchain": "rustc 1.0.0", "run_id": 7001, "files": digests,
            })
            # A binary that names another commit ends the job.
            shutil.rmtree(temp / "release")
            r = subprocess.run(["bash", "-c", script], cwd=repo, env=dict(env, WRONG="0" * 40), capture_output=True, text=True)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("release_version_differs", r.stderr)

    # spec: specs/ap/ci.md#R17
    def test_the_main_release_workflow_runs_only_for_non_train_pushes_to_main_and_builds_without_cache(self):
        text = RELEASE_WORKFLOW.read_text(encoding="utf-8")
        jobs = workflow_jobs(text)
        self.assertEqual(list(jobs), ["release"])
        trigger = text[text.index("\non:\n") + 1:text.index("permissions:\n")]
        self.assertEqual(trigger, "on:\n  push:\n    branches: [main]\n")
        perms = text[text.index("permissions:\n"):text.index("concurrency:\n")].strip().splitlines()
        self.assertEqual(perms, ["permissions:", "  contents: read"])
        for needle in ("secrets.", "vars.", "secrets[", "vars["):
            self.assertNotIn(needle, text)
        release = jobs["release"]
        cond = job_if(release)
        self.assertIs(gha_eval(cond, {"github.event.head_commit.committer.email": "noreply@github.com"}), True)
        self.assertIs(gha_eval(cond, {"github.event.head_commit.committer.email": "ap-merge@localhost"}), False)
        body = "\n".join(release)
        self.assertNotIn("cache", body.replace("no cache", "").lower())
        self.assertIn("    runs-on: ubuntu-24.04", release)
        uses = [ln.split("uses: ")[1].split("@")[0] for ln in release if "uses: " in ln]
        self.assertEqual(uses, ["actions/checkout", "actions/upload-artifact"])
        self.assertIn("          compression-level: 0", release)
        self.assertIn("          name: release", release)
        # The build step produces the same binaries and manifest as rust.yml's release job.
        self.assertEqual(
            step_script(release, "Build the release").replace("release.yml", "rust.yml"),
            step_script(self.jobs["release"], "Build the release"),
        )

    # spec: specs/ap/ci.md#R11
    def test_permissions_are_read_only_and_no_secret_or_variable_reaches_any_step(self):
        perms = [ln.strip() for ln in self.top("permissions") if ln.strip()]
        self.assertEqual(sorted(perms), ["contents: read", "pull-requests: read"])
        for needle in ("secrets.", "vars.", "secrets[", "vars["):
            self.assertNotIn(needle, self.text)
        for name, lines in self.jobs.items():
            self.assertFalse(any(ln.strip().startswith("permissions:") for ln in lines), name)
        # the token is handed only to `scope`
        self.assertEqual([n for n, lines in self.jobs.items() if "github.token" in "\n".join(lines)], ["scope"])


if __name__ == "__main__":
    unittest.main()
