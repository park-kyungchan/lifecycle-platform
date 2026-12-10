"""Tests of ci/test-shards.json, .github/workflows/rust.yml matrix shards, and ./check test --shard."""
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SHARDS_FILE = REPO / "ci" / "test-shards.json"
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


if __name__ == "__main__":
    unittest.main()
