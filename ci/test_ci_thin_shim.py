"""Closed-world Thin-Shim Rule verifier for `.github/workflows/rust.yml` (Wave 21 PR-1a).

Enforces:
- Every non-exempt test-executing `run:` step delegates strictly to `./check <jobname> [allowed-flags]`
  with a strict whole-step grammar: only `set -euo pipefail` + pure literal assignments
  (explicitly rejecting `${{` / `}}`, command/process substitution, redirections, chaining)
  + one `./check` invocation.
- Closed exception set:
  - Exempt infrastructure jobs: `{"scope", "engine-tree", "rust"}`
  - Transitional `"Ontology Gates 1-3 (fail-closed)"`: `<= 1` in `python` job ONLY, requires
    `set -euo pipefail`, forbids failure masking (`|| true`, `; true`, `|| :`, `exit 0`), and
    invokes the exact gate scripts.
  - Transitional `"Ontology Gates 4-5 (observe-only)"`: `<= 1` in `python` job ONLY with
    `continue-on-error: true`.
  - `"Provision disposable PG17 sentinel"`: `== 1` in EACH of `python-pg` and `engine-pg` ONLY
    (duplicate rejected; forbidden elsewhere), coupled to `services.postgres` (`pgvector/pgvector:pg17`),
    `AP_REQUIRE_PG_TESTS: '1'`, Step-0 `PG*` scrub, random 32-hex nonce, explicit `psql` flags,
    `CREATE DATABASE \"ont_ephemeral_${NONCE}\"`, mode-0600 6-field `ont-pg-ci-provisioner.meta`
    (including `run_attempt=$GITHUB_RUN_ATTEMPT`), and `ONT_PG_TEST_NONCE` export to `GITHUB_ENV`.
  - Narrow named setup-only steps (`Verify the pinned commit`, `Install repository-pinned Rust`,
    `Put the engine of the tree on PATH`) verified structurally so no test command hides in them.
"""
from __future__ import annotations

import copy
import re
import unittest
from pathlib import Path

try:
    import yaml
except ImportError as exc:  # pragma: no cover - fail loudly, never skip
    raise RuntimeError("PyYAML is required for ci/test_ci_thin_shim.py") from exc

REPO = Path(__file__).resolve().parent.parent
WORKFLOW = REPO / ".github" / "workflows" / "rust.yml"
CHECK_SCRIPT = REPO / "check"

EXEMPT_INFRA_JOBS = frozenset({"scope", "engine-tree", "rust"})
PG_SENTINEL_JOBS = frozenset({"python-pg", "engine-pg"})
ALLOWED_SETUP_STEP_NAMES = frozenset({
    "Verify the pinned commit",
    "Install repository-pinned Rust",
    "Put the engine of the tree on PATH",
})

LITERAL_ASSIGN_RE = re.compile(
    r"^[A-Za-z_][A-Za-z0-9_]*=(?:[A-Za-z0-9_./:@+-]+|'[^']*')$"
)
CHECK_CMD_RE = re.compile(
    r"^\./check\s+([a-z0-9-]+)(?:\s+([A-Za-z0-9_./:@+${} -]+))?$"
)
MASKING_RE = re.compile(r"(\|\|\s*true\b|;\s*true\b|\|\|\s*:|\bexit\s+0\b)")
FORBIDDEN_META_RE = re.compile(r"([><|;&`]|<\(|>\(|\$\()")


def _registered_check_modes() -> set[str]:
    text = CHECK_SCRIPT.read_text(encoding="utf-8")
    m = re.search(r'(?ms)^case "\$mode" in\s*\n\s*([a-z0-9|-]+)\)', text)
    if not m:
        raise AssertionError("could not parse registered modes from ./check")
    return set(m.group(1).split("|"))


def _validate_thin_shim_step(
    job_name: str,
    step: dict,
    job_cfg: dict,
    check_modes: set[str],
    has_sentinel: bool,
) -> None:
    run = step.get("run")
    if not isinstance(run, str):
        raise AssertionError(f"{job_name}: step {step.get('name')!r} missing string run:")

    lines = [
        ln.strip()
        for ln in run.splitlines()
        if ln.strip() and not ln.strip().startswith("#")
    ]
    if not lines:
        raise AssertionError(f"{job_name}: empty run step {step.get('name')!r}")

    cmd_lines: list[str] = []
    for ln in lines:
        if "${{" in ln or "}}" in ln:
            # Only the matrix shard expression on `./check test --shard ${{ matrix.shard }}` is allowed.
            if not (job_name == "test" and ln == "./check test --shard ${{ matrix.shard }}"):
                raise AssertionError(
                    f"{job_name}: GHA expression expansion forbidden in run script: {ln!r}"
                )
        if ln == "set -euo pipefail":
            if cmd_lines:
                raise AssertionError(f"{job_name}: preamble line after command: {ln!r}")
            continue
        if LITERAL_ASSIGN_RE.fullmatch(ln) and not cmd_lines:
            continue
        if ln.startswith("./check "):
            cmd_lines.append(ln)
        else:
            raise AssertionError(f"{job_name}: disallowed line in Thin-Shim step: {ln!r}")

    if len(cmd_lines) != 1:
        raise AssertionError(
            f"{job_name}: expected exactly 1 ./check command line, got {cmd_lines!r}"
        )

    cmd = cmd_lines[0]
    if job_name == "test" and cmd == "./check test --shard ${{ matrix.shard }}":
        return

    if FORBIDDEN_META_RE.search(cmd):
        raise AssertionError(f"{job_name}: forbidden shell metacharacter in command: {cmd!r}")

    parts = cmd.split()
    if len(parts) < 2 or parts[0] != "./check":
        raise AssertionError(f"{job_name}: invalid ./check command: {cmd!r}")

    mode = parts[1]
    flags = tuple(parts[2:])
    if mode not in check_modes:
        raise AssertionError(f"{job_name}: unknown ./check mode {mode!r}")

    if job_name == "lint":
        if mode not in ("lint", "content") or flags != ():
            raise AssertionError(f"{job_name}: disallowed ./check invocation: {cmd!r}")
        return

    if mode != job_name:
        raise AssertionError(f"{job_name}: must invoke ./check {job_name}, got {cmd!r}")

    if job_name in PG_SENTINEL_JOBS:
        if flags != ("--ci-ephemeral-pg",):
            raise AssertionError(
                f"{job_name}: must pass exactly --ci-ephemeral-pg, got {flags!r}"
            )
        if not has_sentinel:
            raise AssertionError(
                f"{job_name}: --ci-ephemeral-pg requires 'Provision disposable PG17 sentinel' step"
            )
        _validate_pg_job_contract(job_name, job_cfg)
    else:
        if flags != ():
            raise AssertionError(f"{job_name}: unexpected flags in Thin-Shim step: {flags!r}")
        if "--ci-ephemeral-pg" in cmd:
            raise AssertionError(f"{job_name}: --ci-ephemeral-pg forbidden outside PG jobs")


def _validate_pg_job_contract(job_name: str, job_cfg: dict) -> None:
    services = job_cfg.get("services") or {}
    pg_svc = services.get("postgres")
    if not isinstance(pg_svc, dict) or pg_svc.get("image") != "pgvector/pgvector:pg17":
        raise AssertionError(f"{job_name}: missing services.postgres (pgvector/pgvector:pg17)")
    env = job_cfg.get("env") or {}
    if str(env.get("AP_REQUIRE_PG_TESTS")) != "1":
        raise AssertionError(f"{job_name}: job env must set AP_REQUIRE_PG_TESTS: '1'")


def _validate_sentinel_step(job_name: str, step: dict, job_cfg: dict) -> None:
    if job_name not in PG_SENTINEL_JOBS:
        raise AssertionError(f"{job_name}: sentinel step forbidden outside {sorted(PG_SENTINEL_JOBS)}")
    _validate_pg_job_contract(job_name, job_cfg)
    run = step.get("run") or ""
    if "set -euo pipefail" not in run:
        raise AssertionError(f"{job_name}: sentinel step missing set -euo pipefail")
    if "${{" in run or "}}" in run:
        raise AssertionError(f"{job_name}: GHA expression expansion forbidden in sentinel step")
    scrub_idx = run.find("compgen -e PG")
    psql_idx = run.find("psql ")
    if scrub_idx == -1 or psql_idx == -1 or scrub_idx >= psql_idx:
        raise AssertionError(f"{job_name}: sentinel step must scrub PG* before invoking psql")
    if "unset" not in run[scrub_idx:psql_idx]:
        raise AssertionError(f"{job_name}: sentinel step PG* scrub must unset variables")
    for required in (
        "os.urandom(16).hex()",
        "-X -v ON_ERROR_STOP=1",
        '-h "$ONT_PG_TEST_HOST" -p "$ONT_PG_TEST_PORT" -U "$ONT_PG_TEST_USER" -d "$ONT_PG_TEST_DB"',
        'CREATE DATABASE \\"ont_ephemeral_${NONCE}\\"',
        "$RUNNER_TEMP/ont-pg-ci-provisioner.meta",
        "run_id=%s",
        "run_attempt=%s",
        "job=%s",
        "host=%s",
        "port=%s",
        "nonce=%s",
        "$GITHUB_RUN_ID",
        "$GITHUB_RUN_ATTEMPT",
        "$GITHUB_JOB",
        "chmod 0600",
        "ONT_PG_TEST_NONCE=",
        "$GITHUB_ENV",
    ):
        if required not in run:
            raise AssertionError(f"{job_name}: sentinel step missing {required!r}")


def _validate_ontology_gates_step(job_name: str, step: dict) -> None:
    if job_name != "python":
        raise AssertionError(f"{job_name}: Ontology Gates 1-3 step allowed ONLY in python job")
    run = step.get("run") or ""
    if not run.lstrip().startswith("set -euo pipefail"):
        raise AssertionError(f"{job_name}: Ontology Gates 1-3 must begin with set -euo pipefail")
    if "${{" in run or "}}" in run:
        raise AssertionError(f"{job_name}: GHA expression expansion forbidden in Ontology Gates 1-3")
    if MASKING_RE.search(run):
        raise AssertionError(f"{job_name}: Ontology Gates 1-3 must not mask failures")
    for script in (
        "ci/check-schema-use.py",
        "ci/check-schema-design.py",
        "ci/check-schema-downgrade.py",
        "ci/check-schema-criteria.py",
        "ci/check-policy-model-lists.py",
        "ci/check-ontology-pr.py",
    ):
        if script not in run:
            raise AssertionError(f"{job_name}: Ontology Gates 1-3 missing expected script {script!r}")
    # Ensure no arbitrary inline test command was smuggled under this exception name.
    for forbidden in ("pytest", "unittest", "cargo test"):
        if forbidden in run:
            raise AssertionError(f"{job_name}: disallowed command {forbidden!r} in Ontology Gates 1-3")


def _validate_setup_step(job_name: str, name: str, step: dict) -> None:
    run = step.get("run") or ""
    if name == "Verify the pinned commit":
        if "git rev-parse --verify HEAD" not in run or "commit_differs@" not in run:
            raise AssertionError(f"{job_name}: invalid 'Verify the pinned commit' step")
    elif name == "Install repository-pinned Rust":
        if "rust-toolchain.toml" not in run or "rustup toolchain install" not in run:
            raise AssertionError(f"{job_name}: invalid 'Install repository-pinned Rust' step")
    elif name == "Put the engine of the tree on PATH":
        if "engine_version_differs@" not in run or "GITHUB_PATH" not in run:
            raise AssertionError(f"{job_name}: invalid 'Put the engine of the tree on PATH' step")
    for forbidden in ("pytest", "unittest", "cargo test", "./check "):
        if forbidden in run:
            raise AssertionError(f"{job_name}: test command {forbidden!r} hidden in setup step {name!r}")


def validate_workflow(data: dict, check_modes: set[str]) -> None:
    jobs = data.get("jobs")
    if not isinstance(jobs, dict) or not jobs:
        raise AssertionError("workflow missing jobs mapping")

    for job_name, job_cfg in jobs.items():
        if job_name in EXEMPT_INFRA_JOBS:
            continue
        steps = job_cfg.get("steps") or []
        sentinel_count = 0
        gates13_count = 0
        gates45_count = 0
        test_step_count = 0

        for step in steps:
            name = step.get("name")
            if name == "Provision disposable PG17 sentinel":
                sentinel_count += 1

        if job_name in PG_SENTINEL_JOBS and sentinel_count != 1:
            raise AssertionError(
                f"{job_name}: expected exactly 1 'Provision disposable PG17 sentinel' step, got {sentinel_count}"
            )
        if job_name not in PG_SENTINEL_JOBS and sentinel_count != 0:
            raise AssertionError(f"{job_name}: sentinel step forbidden outside PG jobs")

        for step in steps:
            if "uses" in step and "run" not in step:
                continue
            name = step.get("name")
            if name == "Provision disposable PG17 sentinel":
                _validate_sentinel_step(job_name, step, job_cfg)
            elif name == "Ontology Gates 1-3 (fail-closed)":
                gates13_count += 1
                if gates13_count > 1:
                    raise AssertionError(f"{job_name}: duplicate 'Ontology Gates 1-3 (fail-closed)' step")
                _validate_ontology_gates_step(job_name, step)
            elif name == "Ontology Gates 4-5 (observe-only)":
                if job_name != "python":
                    raise AssertionError(f"{job_name}: Ontology Gates 4-5 allowed ONLY in python job")
                gates45_count += 1
                if gates45_count > 1:
                    raise AssertionError(f"{job_name}: duplicate 'Ontology Gates 4-5 (observe-only)' step")
                if step.get("continue-on-error") is not True:
                    raise AssertionError(f"{job_name}: Ontology Gates 4-5 must set continue-on-error: true")
            elif name in ALLOWED_SETUP_STEP_NAMES:
                _validate_setup_step(job_name, name, step)
            else:
                test_step_count += 1
                _validate_thin_shim_step(job_name, step, job_cfg, check_modes, sentinel_count == 1)

        if test_step_count == 0:
            raise AssertionError(f"{job_name}: non-exempt job must have at least one ./check step")


class ThinShimWorkflowTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.data = yaml.safe_load(WORKFLOW.read_text(encoding="utf-8"))
        cls.modes = _registered_check_modes()

    def _clone(self) -> dict:
        return copy.deepcopy(self.data)

    def test_live_workflow_satisfies_closed_world_thin_shim_rule(self) -> None:
        validate_workflow(self.data, self.modes)

    def test_rejects_gha_expression_in_preamble(self) -> None:
        wf = self._clone()
        step = next(s for s in wf["jobs"]["python"]["steps"] if s.get("name") == "Python checks and unit tests")
        step["run"] = "FOO='${{ github.event.pull_request.title }}'\n./check python\n"
        with self.assertRaisesRegex(AssertionError, "GHA expression expansion forbidden"):
            validate_workflow(wf, self.modes)

    def test_rejects_multiline_trailing_command(self) -> None:
        wf = self._clone()
        step = next(s for s in wf["jobs"]["python"]["steps"] if s.get("name") == "Python checks and unit tests")
        step["run"] = "./check python\npytest extra.py\n"
        with self.assertRaisesRegex(AssertionError, "disallowed line"):
            validate_workflow(wf, self.modes)

    def test_rejects_assignment_prefixed_command(self) -> None:
        wf = self._clone()
        step = next(s for s in wf["jobs"]["python"]["steps"] if s.get("name") == "Python checks and unit tests")
        step["run"] = "VAR=x pytest extra.py\n"
        with self.assertRaisesRegex(AssertionError, "disallowed line"):
            validate_workflow(wf, self.modes)

    def test_rejects_shell_chaining_redirection_and_substitution(self) -> None:
        for bad in (
            "./check python && echo ok",
            "./check python || true",
            "./check python; echo ok",
            "./check python > /tmp/out",
            "./check python | cat",
            "./check python $(echo hi)",
            "./check python `echo hi`",
            "./check python <(cat /dev/null)",
        ):
            with self.subTest(bad=bad):
                wf = self._clone()
                step = next(s for s in wf["jobs"]["python"]["steps"] if s.get("name") == "Python checks and unit tests")
                step["run"] = bad + "\n"
                with self.assertRaises(AssertionError):
                    validate_workflow(wf, self.modes)

    def test_rejects_bogus_exception_step_name(self) -> None:
        wf = self._clone()
        wf["jobs"]["python"]["steps"].append({"name": "Bogus Exception", "run": "echo hi\n"})
        with self.assertRaisesRegex(AssertionError, "disallowed line"):
            validate_workflow(wf, self.modes)

    def test_rejects_reused_or_duplicate_ontology_gates_step(self) -> None:
        wf = self._clone()
        wf["jobs"]["lint"]["steps"].append({
            "name": "Ontology Gates 1-3 (fail-closed)",
            "run": "set -euo pipefail\npython3 -I -B ci/check-schema-use.py\n",
        })
        with self.assertRaisesRegex(AssertionError, "ONLY in python job"):
            validate_workflow(wf, self.modes)

        wf2 = self._clone()
        step = next(s for s in wf2["jobs"]["python"]["steps"] if s.get("name") == "Ontology Gates 1-3 (fail-closed)")
        wf2["jobs"]["python"]["steps"].append(copy.deepcopy(step))
        with self.assertRaisesRegex(AssertionError, "duplicate 'Ontology Gates 1-3"):
            validate_workflow(wf2, self.modes)

        wf3 = self._clone()
        step = next(s for s in wf3["jobs"]["python"]["steps"] if s.get("name") == "Ontology Gates 1-3 (fail-closed)")
        step["run"] += "python3 -m unittest\n"
        with self.assertRaisesRegex(AssertionError, "disallowed command"):
            validate_workflow(wf3, self.modes)

    def test_rejects_masked_failure_in_ontology_gates(self) -> None:
        for mask in (" || true", "; true", " || :", "\nexit 0"):
            with self.subTest(mask=mask):
                wf = self._clone()
                step = next(s for s in wf["jobs"]["python"]["steps"] if s.get("name") == "Ontology Gates 1-3 (fail-closed)")
                step["run"] = step["run"].replace(
                    "python3 -I -B ci/check-schema-use.py",
                    f"python3 -I -B ci/check-schema-use.py{mask}",
                )
                with self.assertRaisesRegex(AssertionError, "must not mask failures"):
                    validate_workflow(wf, self.modes)

    def test_rejects_duplicate_or_misplaced_sentinel_step(self) -> None:
        wf = self._clone()
        sent = next(s for s in wf["jobs"]["python-pg"]["steps"] if s.get("name") == "Provision disposable PG17 sentinel")
        wf["jobs"]["python-pg"]["steps"].append(copy.deepcopy(sent))
        with self.assertRaisesRegex(AssertionError, "expected exactly 1"):
            validate_workflow(wf, self.modes)

        wf2 = self._clone()
        wf2["jobs"]["python"]["steps"].append(copy.deepcopy(sent))
        with self.assertRaisesRegex(AssertionError, "sentinel step forbidden"):
            validate_workflow(wf2, self.modes)

    def test_rejects_sentinel_missing_scrub_or_run_attempt(self) -> None:
        wf = self._clone()
        sent = next(s for s in wf["jobs"]["python-pg"]["steps"] if s.get("name") == "Provision disposable PG17 sentinel")
        sent["run"] = sent["run"].replace('for v in $(compgen -e PG || true); do unset "$v"; done\n', "")
        with self.assertRaisesRegex(AssertionError, "scrub PG\\*"):
            validate_workflow(wf, self.modes)

        wf2 = self._clone()
        sent2 = next(s for s in wf2["jobs"]["engine-pg"]["steps"] if s.get("name") == "Provision disposable PG17 sentinel")
        sent2["run"] = sent2["run"].replace("run_attempt=%s\\n", "")
        with self.assertRaisesRegex(AssertionError, "run_attempt=%s"):
            validate_workflow(wf2, self.modes)

    def test_rejects_ci_ephemeral_pg_flag_outside_pg_jobs_or_missing_require(self) -> None:
        wf = self._clone()
        step = next(s for s in wf["jobs"]["python"]["steps"] if s.get("name") == "Python checks and unit tests")
        step["run"] = "./check python --ci-ephemeral-pg\n"
        with self.assertRaisesRegex(AssertionError, "unexpected flags"):
            validate_workflow(wf, self.modes)

        wf2 = self._clone()
        del wf2["jobs"]["python-pg"]["env"]["AP_REQUIRE_PG_TESTS"]
        with self.assertRaisesRegex(AssertionError, "AP_REQUIRE_PG_TESTS"):
            validate_workflow(wf2, self.modes)

    def test_rejects_missing_set_euo_pipefail_in_ontology_gates(self) -> None:
        wf = self._clone()
        step = next(s for s in wf["jobs"]["python"]["steps"] if s.get("name") == "Ontology Gates 1-3 (fail-closed)")
        step["run"] = step["run"].replace("set -euo pipefail\n", "", 1)
        with self.assertRaisesRegex(AssertionError, "set -euo pipefail"):
            validate_workflow(wf, self.modes)


if __name__ == "__main__":
    unittest.main()
