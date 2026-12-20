"""Closed-world Thin-Shim Rule verifier for `.github/workflows/rust.yml` (Wave 21 PR-1a).

Enforces:
- Every non-exempt test-executing `run:` step delegates strictly to `./check <jobname> [allowed-flags]`
  with strict step properties (no `continue-on-error`, no custom `shell`, only authorized `if:`)
  and a strict whole-step grammar: only `set -euo pipefail` + pure literal assignments
  (explicitly rejecting `${{` / `}}` across the ENTIRE raw script BEFORE comment stripping,
  command/process substitution, redirections, chaining) + one `./check` invocation.
- Closed exception set:
  - Exempt infrastructure jobs: `{"scope", "engine-tree", "rust"}` (sentinel still forbidden globally).
  - Transitional `"Ontology Gates 1-3 (fail-closed)"`: `<= 1` in `python` job ONLY, no `if:`,
    no `continue-on-error`, requires `set -euo pipefail`, forbids `set +e`/`+u`/`+o pipefail`,
    forbids failure masking (`|| true`, `; true`, `|| :`, `exit 0`), and invokes the exact
    gate scripts in non-comment lines.
  - Transitional `"Ontology Gates 4-5 (observe-only)"`: `<= 1` in `python` job ONLY with
    `continue-on-error: true`, strict expected body (no test commands or arbitrary scripts).
  - `"Provision disposable PG17 sentinel"`: `== 1` validated `run:` step in EACH of `python-pg`
    and `engine-pg` ONLY (duplicate or `uses:` step rejected; forbidden across ALL other jobs
    including infra jobs!), coupled to `services.postgres` (`pgvector/pgvector:pg17`),
    `AP_REQUIRE_PG_TESTS: '1'`, non-comment Step-0 `PG*` scrub, random 32-hex nonce, explicit
    `psql` flags, `CREATE DATABASE \"ont_ephemeral_${NONCE}\"`, mode-0600 6-field
    `ont-pg-ci-provisioner.meta` (including `run_attempt=$GITHUB_RUN_ATTEMPT`), and
    `ONT_PG_TEST_NONCE` export to `GITHUB_ENV`.
  - Narrow named setup-only steps (`Verify the pinned commit`, `Install repository-pinned Rust`,
    `Put the engine of the tree on PATH`) bounded strictly to expected commands.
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
CANONICAL_SENTINEL_LINES = (
    "set -euo pipefail",
    'for v in $(compgen -e PG || true); do unset "$v"; done',
    "if ! command -v psql >/dev/null 2>&1; then",
    "sudo apt-get update",
    "sudo apt-get install -y --no-install-recommends postgresql-client",
    "fi",
    'NONCE="$(python3 -I -B -c \'import os; print(os.urandom(16).hex())\')"',
    'PGPASSWORD="$ONT_PG_TEST_PASSWORD" PGOPTIONS="" \\',
    "psql -X -v ON_ERROR_STOP=1 \\",
    '-h "$ONT_PG_TEST_HOST" -p "$ONT_PG_TEST_PORT" -U "$ONT_PG_TEST_USER" -d "$ONT_PG_TEST_DB" \\',
    '-c "CREATE DATABASE \\"ont_ephemeral_${NONCE}\\";" >/dev/null',
    'meta_path="$RUNNER_TEMP/ont-pg-ci-provisioner.meta"',
    'rm -f -- "$meta_path"',
    "(umask 077; printf 'run_id=%s\\nrun_attempt=%s\\njob=%s\\nhost=%s\\nport=%s\\nnonce=%s\\n' \\",
    '"$GITHUB_RUN_ID" "$GITHUB_RUN_ATTEMPT" "$GITHUB_JOB" \\',
    '"$ONT_PG_TEST_HOST" "$ONT_PG_TEST_PORT" "$NONCE" > "$meta_path")',
    'chmod 0600 "$meta_path"',
    'printf \'ONT_PG_TEST_NONCE=%s\\n\' "$NONCE" >> "$GITHUB_ENV"',
)

CANONICAL_ONTOLOGY_GATES_13_LINES = (
    "set -euo pipefail",
    "python3 -I -B ci/check-schema-use.py",
    'base_sha="${BASE_SHA:-}"',
    'if [ -z "$base_sha" ] && [ "${GITHUB_EVENT_NAME:-}" != schedule ]; then',
    'echo "base_sha_missing@.github/workflows/rust.yml: BASE_SHA required for event \'${GITHUB_EVENT_NAME:-unknown}\'" >&2',
    "exit 1",
    "fi",
    'if [ -n "$base_sha" ]; then',
    'if ! [[ "$base_sha" =~ ^[0-9a-f]{40}$ ]]; then',
    'echo "base_sha_invalid@.github/workflows/rust.yml: invalid BASE_SHA \'$base_sha\'" >&2',
    "exit 1",
    "fi",
    'if ! git cat-file -e "${base_sha}^{commit}" 2>/dev/null; then',
    'if ! git fetch --no-tags --depth=1 origin "$base_sha" >&2; then',
    'echo "base_sha_unreadable@.github/workflows/rust.yml: failed to fetch $base_sha" >&2',
    "exit 1",
    "fi",
    "fi",
    "fi",
    'if [ -n "$base_sha" ] && git cat-file -e "$base_sha:ci/schema-design-debt.json" 2>/dev/null; then',
    'python3 -I -B ci/check-schema-design.py --max-debt 92 --base-debt "$base_sha"',
    "else",
    "python3 -I -B ci/check-schema-design.py --max-debt 92",
    "fi",
    'if [ -n "$base_sha" ] && git cat-file -e "$base_sha:ontology/work.schema.json" 2>/dev/null; then',
    'python3 -I -B ci/check-schema-downgrade.py --base-ref "$base_sha"',
    'if ! git diff --quiet "$base_sha" HEAD -- ontology/work.schema.json; then',
    'python3 -I -B ci/check-schema-criteria.py --base-ref "$base_sha"',
    "fi",
    "fi",
    'if [ -n "$base_sha" ]; then',
    'python3 -I -B ci/check-policy-model-lists.py --git --base-ref "$base_sha"',
    "fi",
    'if { [ "${GITHUB_EVENT_NAME:-}" = pull_request ] || [ "${GITHUB_EVENT_NAME:-}" = workflow_dispatch ]; } && [ -n "$base_sha" ]; then',
    'if ! git diff --quiet "$base_sha" HEAD -- ontology/; then',
    'if [ "${GITHUB_EVENT_NAME:-}" = workflow_dispatch ]; then',
    'if ! PR_BODY=$(timeout 30 gh api "repos/${GITHUB_REPOSITORY}/pulls/${INPUT_PULL_REQUEST}" --jq \'.body // ""\' 2>/dev/null); then',
    'echo "pr_body_unread@.github/workflows/rust.yml: failed to read PR body for ${INPUT_PULL_REQUEST}" >&2',
    "exit 1",
    "fi",
    "export PR_BODY",
    "fi",
    "python3 -I -B ci/check-ontology-pr.py --pr-body-env PR_BODY",
    "fi",
    "fi",
)

CANONICAL_ONTOLOGY_GATES_45_LINES = (
    "set -euo pipefail",
    'base_sha="${BASE_SHA:-}"',
    'if [ -n "$base_sha" ] && ! git cat-file -e "${base_sha}^{commit}" 2>/dev/null; then',
    'git fetch --no-tags --depth=1 origin "$base_sha" >&2',
    "fi",
    'if [ -z "$base_sha" ] || git diff --quiet "$base_sha" HEAD -- ontology/work.schema.json; then',
    'echo "gates 4-5 (observe-only): ontology/work.schema.json unchanged"',
    "exit 0",
    "fi",
    "missing=0",
    'if [ ! -d ontology/scenarios ] || [ -z "$(find ontology/scenarios -type f -print -quit)" ]; then',
    'echo "warning: gate 4 (observe-only): ontology/scenarios/ has no scenario fixtures for schema change"',
    "missing=1",
    "fi",
    'changed_ontology=$(git diff --name-only "$base_sha" HEAD -- ontology/)',
    'if [ -z "$(printf \'%s\\n\' "$changed_ontology" | grep -iE \'drill|rehearsal|eval\' || true)" ]; then',
    'echo "warning: gate 5 (observe-only): no cross-model drill, rehearsal, or eval file changed under ontology/"',
    "missing=1",
    "fi",
    'exit "$missing"',
)

CANONICAL_SETUP_LINES = {
    "Verify the pinned commit": (
        "set -euo pipefail",
        "head=$(git rev-parse --verify HEAD)",
        'if ! [[ "$PINNED_COMMIT" =~ ^[0-9a-f]{40}$ ]] || [ "$head" != "$PINNED_COMMIT" ]; then',
        'echo "commit_differs@.github/workflows/rust.yml: checked out ${head:-none}, scope pinned ${PINNED_COMMIT:-none}" >&2',
        "exit 1",
        "fi",
    ),
    "Install repository-pinned Rust": (
        "set -euo pipefail",
        'toolchain="$(sed -n \'s/^channel = "\\([^"]*\\)"/\\1/p\' rust-toolchain.toml)"',
        'test -n "$toolchain"',
        'rustup toolchain install "$toolchain" --profile minimal --component clippy --component rustfmt',
    ),
    "Put the engine of the tree on PATH": (
        "set -euo pipefail",
        'version=$("$HOME/engine-tree/bin/ont" --version 2>/dev/null || true)',
        'read -r w1 w2 w3 extra <<<"$version" || true',
        'if [ "${w1:-}" != ont ] || [ -z "${w2:-}" ] || [ "${w3:-}" != "$TREE_ID" ] || [ -n "${extra:-}" ]; then',
        'echo "engine_version_differs@.github/workflows/rust.yml" >&2',
        "exit 1",
        "fi",
        'echo "$version"',
        'echo "$HOME/engine-tree/bin" >> "$GITHUB_PATH"',
    ),
}

LINT_ALLOWED_IFS = frozenset({
    "needs.scope.outputs.run_rust == 'false'",
    "needs.scope.outputs.run_rust == 'true'",
})

LITERAL_ASSIGN_RE = re.compile(
    r"^[A-Za-z_][A-Za-z0-9_]*=(?:[A-Za-z0-9_./:@+-]+|'[^']*')$"
)
MASKING_RE = re.compile(r"(\|\|\s*true\b|;\s*true\b|\|\|\s*:|\bexit\s+0\b)")
DISABLE_STRICT_RE = re.compile(r"\bset\s+(?:\+[euo]|-o\s+nopipefail|\+o\s+pipefail)\b")
FORBIDDEN_META_RE = re.compile(r"([><|;&`]|<\(|>\(|\$\()")


_NON_LF_LINE_SEPS = ("\r", "\v", "\f", "\x1c", "\x1d", "\x1e", "\x85", "\u2028", "\u2029")


def _strip_comments(run: str) -> list[str]:
    if any(ch in run for ch in _NON_LF_LINE_SEPS):
        raise AssertionError("non-LF line separator forbidden in run script")
    return [
        ln.strip()
        for ln in run.split("\n")
        if ln.strip() and not ln.strip().startswith("#")
    ]


def _check_step_props(
    job_name: str,
    step: dict,
    *,
    allow_continue_on_error: bool = False,
    allowed_ifs: frozenset[str] = frozenset(),
    allow_shell_bash: bool = True,
) -> None:
    label = f"{job_name}:{step.get('name')!r}"
    if not allow_continue_on_error and step.get("continue-on-error") is not None:
        raise AssertionError(f"{label}: continue-on-error forbidden")
    shell = step.get("shell")
    if shell is not None:
        if not allow_shell_bash or shell != "bash":
            raise AssertionError(f"{label}: disallowed shell {shell!r}")
    cond = step.get("if")
    if cond is not None and cond not in allowed_ifs:
        raise AssertionError(f"{label}: disallowed if condition {cond!r}")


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

    # H3: enforce execution-affecting step properties.
    allowed_ifs = LINT_ALLOWED_IFS if job_name == "lint" else frozenset()
    _check_step_props(job_name, step, allowed_ifs=allowed_ifs)

    # H4: inspect FULL RAW script for GHA expressions BEFORE stripping comments.
    if "${{" in run or "}}" in run:
        lines_pre = _strip_comments(run)
        if not (
            job_name == "test"
            and lines_pre == ["./check test --shard ${{ matrix.shard }}"]
            and run.count("${{") == 1
            and run.count("}}") == 1
        ):
            raise AssertionError(
                f"{job_name}: GHA expression expansion forbidden in raw run script"
            )

    lines = _strip_comments(run)
    if not lines:
        raise AssertionError(f"{job_name}: empty run step {step.get('name')!r}")

    cmd_lines: list[str] = []
    for ln in lines:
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
        expected_if = (
            "needs.scope.outputs.run_rust == 'false'"
            if mode == "content"
            else "needs.scope.outputs.run_rust == 'true'"
        )
        if step.get("if") != expected_if:
            raise AssertionError(
                f"{job_name}: ./check {mode} requires exact if {expected_if!r}, got {step.get('if')!r}"
            )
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
                f"{job_name}: --ci-ephemeral-pg requires validated 'Provision disposable PG17 sentinel' run step"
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
    _check_step_props(job_name, step)
    if "uses" in step or not isinstance(step.get("run"), str):
        raise AssertionError(f"{job_name}: sentinel step must be a run: step, not uses:")
    _validate_pg_job_contract(job_name, job_cfg)

    raw_run = step["run"]
    if "${{" in raw_run or "}}" in raw_run:
        raise AssertionError(f"{job_name}: GHA expression expansion forbidden in sentinel step")
    active_lines = tuple(_strip_comments(raw_run))
    if active_lines != CANONICAL_SENTINEL_LINES:
        raise AssertionError(
            f"{job_name}: sentinel step body does not match canonical pinned executable lines"
        )


def _validate_ontology_gates_step(job_name: str, step: dict) -> None:
    if job_name != "python":
        raise AssertionError(f"{job_name}: Ontology Gates 1-3 step allowed ONLY in python job")
    _check_step_props(job_name, step)
    raw_run = step.get("run")
    if not isinstance(raw_run, str):
        raise AssertionError(f"{job_name}: Ontology Gates 1-3 missing string run:")
    if "${{" in raw_run or "}}" in raw_run:
        raise AssertionError(f"{job_name}: GHA expression expansion forbidden in Ontology Gates 1-3")
    active_lines = tuple(_strip_comments(raw_run))
    active = "\n".join(active_lines)
    if not active_lines or active_lines[0] != "set -euo pipefail":
        raise AssertionError(f"{job_name}: Ontology Gates 1-3 must begin with set -euo pipefail")
    if DISABLE_STRICT_RE.search(active):
        raise AssertionError(f"{job_name}: Ontology Gates 1-3 must not disable strict shell flags")
    if MASKING_RE.search(active):
        raise AssertionError(f"{job_name}: Ontology Gates 1-3 must not mask failures")
    if active_lines != CANONICAL_ONTOLOGY_GATES_13_LINES:
        raise AssertionError(
            f"{job_name}: Ontology Gates 1-3 body does not match canonical pinned executable lines"
        )


def _validate_ontology_gates_45_step(job_name: str, step: dict) -> None:
    if job_name != "python":
        raise AssertionError(f"{job_name}: Ontology Gates 4-5 allowed ONLY in python job")
    if step.get("continue-on-error") is not True:
        raise AssertionError(f"{job_name}: Ontology Gates 4-5 must set continue-on-error: true")
    _check_step_props(job_name, step, allow_continue_on_error=True)
    raw_run = step.get("run")
    if not isinstance(raw_run, str) or "${{" in raw_run or "}}" in raw_run:
        raise AssertionError(f"{job_name}: invalid Ontology Gates 4-5 run block")
    active_lines = tuple(_strip_comments(raw_run))
    if active_lines != CANONICAL_ONTOLOGY_GATES_45_LINES:
        raise AssertionError(
            f"{job_name}: Ontology Gates 4-5 body does not match canonical pinned executable lines"
        )


def _validate_setup_step(job_name: str, name: str, step: dict) -> None:
    allowed_ifs = frozenset({
        "steps.tree-cache.outputs.cache-hit != 'true'",
        "needs.scope.outputs.run_rust == 'true'",
    })
    _check_step_props(job_name, step, allowed_ifs=allowed_ifs)
    raw_run = step.get("run")
    if not isinstance(raw_run, str) or "${{" in raw_run or "}}" in raw_run:
        raise AssertionError(f"{job_name}: invalid setup step {name!r}")
    active_lines = tuple(_strip_comments(raw_run))
    canonical = CANONICAL_SETUP_LINES.get(name)
    if canonical is None or active_lines != canonical:
        raise AssertionError(
            f"{job_name}: setup step {name!r} body does not match canonical pinned executable lines"
        )


def validate_workflow(data: dict, check_modes: set[str]) -> None:
    if data.get("defaults") is not None:
        raise AssertionError("workflow-level defaults forbidden (prevents inherited shell override)")
    jobs = data.get("jobs")
    if not isinstance(jobs, dict) or not jobs:
        raise AssertionError("workflow missing jobs mapping")

    # H3/H5: forbid inherited job defaults and enforce sentinel placement globally across ALL jobs.
    for job_name, job_cfg in jobs.items():
        if job_cfg.get("defaults") is not None:
            raise AssertionError(f"{job_name}: job-level defaults forbidden (prevents inherited shell override)")
        steps = job_cfg.get("steps") or []
        sentinel_steps = [s for s in steps if s.get("name") == "Provision disposable PG17 sentinel"]
        if job_name in PG_SENTINEL_JOBS:
            if len(sentinel_steps) != 1:
                raise AssertionError(
                    f"{job_name}: expected exactly 1 'Provision disposable PG17 sentinel' step, got {len(sentinel_steps)}"
                )
        elif sentinel_steps:
            raise AssertionError(f"{job_name}: sentinel step forbidden outside {sorted(PG_SENTINEL_JOBS)}")

    for job_name, job_cfg in jobs.items():
        if job_name in EXEMPT_INFRA_JOBS:
            continue
        steps = job_cfg.get("steps") or []
        validated_sentinel = False
        gates13_count = 0
        gates45_count = 0
        test_step_count = 0

        for step in steps:
            name = step.get("name")
            if name == "Provision disposable PG17 sentinel":
                _validate_sentinel_step(job_name, step, job_cfg)
                validated_sentinel = True
                continue
            if "uses" in step and "run" not in step:
                continue
            if name == "Ontology Gates 1-3 (fail-closed)":
                gates13_count += 1
                if gates13_count > 1:
                    raise AssertionError(f"{job_name}: duplicate 'Ontology Gates 1-3 (fail-closed)' step")
                _validate_ontology_gates_step(job_name, step)
            elif name == "Ontology Gates 4-5 (observe-only)":
                gates45_count += 1
                if gates45_count > 1:
                    raise AssertionError(f"{job_name}: duplicate 'Ontology Gates 4-5 (observe-only)' step")
                _validate_ontology_gates_45_step(job_name, step)
            elif name in ALLOWED_SETUP_STEP_NAMES:
                _validate_setup_step(job_name, name, step)
            else:
                test_step_count += 1
                _validate_thin_shim_step(job_name, step, job_cfg, check_modes, validated_sentinel)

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

    def test_rejects_gha_expression_in_preamble_and_comments(self) -> None:
        for snippet in (
            "FOO='${{ github.event.pull_request.title }}'\n./check python\n",
            "# ${{ github.event.pull_request.body }}\n./check python\n",
        ):
            with self.subTest(snippet=snippet):
                wf = self._clone()
                step = next(s for s in wf["jobs"]["python"]["steps"] if s.get("name") == "Python checks and unit tests")
                step["run"] = snippet
                with self.assertRaisesRegex(AssertionError, "GHA expression expansion forbidden"):
                    validate_workflow(wf, self.modes)

    def test_rejects_continue_on_error_false_if_and_custom_shell(self) -> None:
        for prop, val in (
            ("continue-on-error", True),
            ("if", "false"),
            ("shell", "sh"),
        ):
            with self.subTest(prop=prop):
                wf = self._clone()
                step = next(s for s in wf["jobs"]["python"]["steps"] if s.get("name") == "Python checks and unit tests")
                step[prop] = val
                with self.assertRaises(AssertionError):
                    validate_workflow(wf, self.modes)

    def test_rejects_commented_out_requirements_and_set_plus_e(self) -> None:
        wf = self._clone()
        step = next(s for s in wf["jobs"]["python"]["steps"] if s.get("name") == "Ontology Gates 1-3 (fail-closed)")
        step["run"] = step["run"].replace(
            "python3 -I -B ci/check-schema-use.py",
            "# python3 -I -B ci/check-schema-use.py",
        )
        with self.assertRaisesRegex(AssertionError, "canonical pinned executable lines"):
            validate_workflow(wf, self.modes)

        wf2 = self._clone()
        step2 = next(s for s in wf2["jobs"]["python"]["steps"] if s.get("name") == "Ontology Gates 1-3 (fail-closed)")
        step2["run"] = step2["run"].replace("set -euo pipefail\n", "set -euo pipefail\nset +e\n", 1)
        with self.assertRaisesRegex(AssertionError, "disable strict shell flags"):
            validate_workflow(wf2, self.modes)

    def test_rejects_smuggled_python_in_setup_and_gate45(self) -> None:
        wf = self._clone()
        step = next(s for s in wf["jobs"]["python"]["steps"] if s.get("name") == "Verify the pinned commit")
        step["run"] += "python3 -c 'print(1)'\n"
        with self.assertRaisesRegex(AssertionError, "canonical pinned executable lines"):
            validate_workflow(wf, self.modes)

        wf2 = self._clone()
        step2 = next(s for s in wf2["jobs"]["python"]["steps"] if s.get("name") == "Ontology Gates 4-5 (observe-only)")
        step2["run"] += "python3 -c 'print(1)'\n"
        with self.assertRaisesRegex(AssertionError, "canonical pinned executable lines"):
            validate_workflow(wf2, self.modes)

    def test_rejects_inherited_defaults_shell_and_swapped_lint_condition(self) -> None:
        wf = self._clone()
        wf["jobs"]["python"]["defaults"] = {"run": {"shell": "bash -n {0}"}}
        with self.assertRaisesRegex(AssertionError, "defaults forbidden"):
            validate_workflow(wf, self.modes)

        wf2 = self._clone()
        wf2["defaults"] = {"run": {"shell": "bash -n {0}"}}
        with self.assertRaisesRegex(AssertionError, "workflow-level defaults forbidden"):
            validate_workflow(wf2, self.modes)

        wf3 = self._clone()
        lint_step = next(s for s in wf3["jobs"]["lint"]["steps"] if s.get("name") == "Lint")
        lint_step["if"] = "needs.scope.outputs.run_rust == 'false'"
        with self.assertRaisesRegex(AssertionError, "requires exact if"):
            validate_workflow(wf3, self.modes)

    def test_rejects_codex_r2_h5_exception_body_bypasses(self) -> None:
        wf1 = self._clone()
        sent = next(s for s in wf1["jobs"]["python-pg"]["steps"] if s.get("name") == "Provision disposable PG17 sentinel")
        sent["run"] = sent["run"].replace(
            'for v in $(compgen -e PG || true); do unset "$v"; done',
            "echo 'compgen -e PG unset'",
        )
        with self.assertRaisesRegex(AssertionError, "canonical pinned executable lines"):
            validate_workflow(wf1, self.modes)

        wf2 = self._clone()
        g13 = next(s for s in wf2["jobs"]["python"]["steps"] if s.get("name") == "Ontology Gates 1-3 (fail-closed)")
        g13["run"] = g13["run"].replace(
            "python3 -I -B ci/check-schema-use.py",
            "echo 'python3 -I -B ci/check-schema-use.py'",
        )
        with self.assertRaisesRegex(AssertionError, "canonical pinned executable lines"):
            validate_workflow(wf2, self.modes)

        wf3 = self._clone()
        g45 = next(s for s in wf3["jobs"]["python"]["steps"] if s.get("name") == "Ontology Gates 4-5 (observe-only)")
        g45["run"] += "bash scripts/test-deliver.sh\n"
        with self.assertRaisesRegex(AssertionError, "canonical pinned executable lines"):
            validate_workflow(wf3, self.modes)

        wf4 = self._clone()
        setup = next(s for s in wf4["jobs"]["python"]["steps"] if s.get("name") == "Verify the pinned commit")
        setup["run"] += 'echo "$(cargo test --locked)"\n'
        with self.assertRaisesRegex(AssertionError, "canonical pinned executable lines"):
            validate_workflow(wf4, self.modes)

    def test_rejects_unicode_line_separator_comment_bypass(self) -> None:
        wf = self._clone()
        g13 = next(s for s in wf["jobs"]["python"]["steps"] if s.get("name") == "Ontology Gates 1-3 (fail-closed)")
        g13["run"] = g13["run"].replace(
            "python3 -I -B ci/check-schema-use.py",
            "# bypass\u2028python3 -I -B ci/check-schema-use.py",
        )
        with self.assertRaisesRegex(AssertionError, "non-LF line separator forbidden"):
            validate_workflow(wf, self.modes)

    def test_rejects_sentinel_in_infra_job_and_uses_sentinel(self) -> None:
        wf = self._clone()
        wf["jobs"]["scope"]["steps"].append({"name": "Provision disposable PG17 sentinel", "run": "true\n"})
        with self.assertRaisesRegex(AssertionError, "sentinel step forbidden"):
            validate_workflow(wf, self.modes)

        wf2 = self._clone()
        idx = next(i for i, s in enumerate(wf2["jobs"]["python-pg"]["steps"]) if s.get("name") == "Provision disposable PG17 sentinel")
        wf2["jobs"]["python-pg"]["steps"][idx] = {
            "name": "Provision disposable PG17 sentinel",
            "uses": "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1",
        }
        with self.assertRaisesRegex(AssertionError, "must be a run: step"):
            validate_workflow(wf2, self.modes)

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
        with self.assertRaisesRegex(AssertionError, "canonical pinned executable lines"):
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
        with self.assertRaisesRegex(AssertionError, "canonical pinned executable lines"):
            validate_workflow(wf, self.modes)

        wf2 = self._clone()
        sent2 = next(s for s in wf2["jobs"]["engine-pg"]["steps"] if s.get("name") == "Provision disposable PG17 sentinel")
        sent2["run"] = sent2["run"].replace("run_attempt=%s\\n", "")
        with self.assertRaisesRegex(AssertionError, "canonical pinned executable lines"):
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
