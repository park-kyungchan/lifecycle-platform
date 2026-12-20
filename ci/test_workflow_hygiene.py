"""Closed-world workflow hygiene invariant for `.github/workflows/*.y{,a}ml` (Wave 21 PR-1b, S3, R2-MF-2).

Guards `lifecycle-platform` workflows ONLY (optional `--repo <dir>` CLI flag for manual checks;
never reads sibling repos in CI). Fails loudly if PyYAML is unavailable — never silently skips.
"""
from __future__ import annotations

import argparse
import re
import sys
import tempfile
import unittest
from pathlib import Path

try:
    import yaml
except ImportError as exc:  # pragma: no cover - fail loudly, never skip (S3)
    raise RuntimeError("PyYAML is required for ci/test_workflow_hygiene.py") from exc

REPO = Path(__file__).resolve().parent.parent
READ_ONLY_PERMS = frozenset({"read", "none"})
SHA40_RE = re.compile(r"^[0-9a-f]{40}$")
ALLOW_WRITE_RE = re.compile(r"#\s*hygiene-allow-write:\s*\S+")
ALLOW_TIMEOUT_RE = re.compile(r"#\s*hygiene-allow-timeout:\s*\S+")
JOB_HEADER_RE = re.compile(r"^  ([A-Za-z0-9_-]+):\s*(?:#.*)?$")


def _is_expr(value: object) -> bool:
    return isinstance(value, str) and "${{" in value and "}}" in value


def _has_allow_comment(raw_lines: list[str], job_name: str, regex: re.Pattern[str]) -> bool:
    """Return True if the job block carries a matching `# hygiene-allow-*: <reason>` comment."""
    in_job = False
    for idx, line in enumerate(raw_lines):
        m = JOB_HEADER_RE.match(line)
        if m:
            if in_job:
                break
            if m.group(1) == job_name:
                in_job = True
                # Allow annotation on the line immediately preceding the job header as well.
                if idx > 0 and regex.search(raw_lines[idx - 1]):
                    return True
            continue
        if in_job:
            if line and not line.startswith(" "):
                break
            if regex.search(line):
                return True
    return False


def _is_read_only_permissions(perms: object) -> bool:
    if perms == "read-all":
        return True
    if isinstance(perms, dict):
        return all(isinstance(v, str) and v in READ_ONLY_PERMS for v in perms.values())
    return False


def _has_write_permission(perms: object) -> bool:
    if perms == "write-all":
        return True
    if isinstance(perms, dict):
        return any(v == "write" for v in perms.values())
    return False


def validate_workflow_text(name: str, raw_text: str) -> None:
    data = yaml.safe_load(raw_text)
    if not isinstance(data, dict):
        raise AssertionError(f"{name}: workflow YAML must be a mapping")
    raw_lines = raw_text.splitlines()

    # (a) Top-level permissions must exist and be read-only / none.
    if "permissions" not in data:
        raise AssertionError(f"{name}: missing top-level permissions:")
    top_perms = data["permissions"]
    if not _is_read_only_permissions(top_perms):
        raise AssertionError(f"{name}: top-level permissions must be read-only/none, got {top_perms!r}")

    # (b) Top-level concurrency must specify non-empty group and cancel-in-progress.
    conc = data.get("concurrency")
    if not isinstance(conc, dict):
        raise AssertionError(f"{name}: missing top-level concurrency mapping")
    group = conc.get("group")
    if not isinstance(group, str) or not group.strip():
        raise AssertionError(f"{name}: concurrency.group must be a non-empty string")
    if "cancel-in-progress" not in conc:
        raise AssertionError(f"{name}: concurrency missing cancel-in-progress")
    cip = conc["cancel-in-progress"]
    if not (isinstance(cip, bool) or _is_expr(cip)):
        raise AssertionError(f"{name}: concurrency.cancel-in-progress must be bool or GHA expr, got {cip!r}")

    # (d) YAML 1.1 parses `on:` as boolean True.
    triggers = data.get(True, data.get("on"))
    if not isinstance(triggers, dict):
        raise AssertionError(f"{name}: workflow 'on:' trigger must be a mapping")
    if "push" in triggers:
        push_cfg = triggers["push"]
        if not isinstance(push_cfg, dict):
            raise AssertionError(f"{name}: on.push must specify branches: or tags:")
        has_branches = isinstance(push_cfg.get("branches"), list) and len(push_cfg["branches"]) > 0
        has_tags = isinstance(push_cfg.get("tags"), list) and len(push_cfg["tags"]) > 0
        if not (has_branches or has_tags):
            raise AssertionError(f"{name}: on.push must specify non-empty branches: or tags:")

    # (e) workflow_dispatch E2E-7 / R2-MF-2 alignment when pull_request/head dispatch is used.
    wd = triggers.get("workflow_dispatch")
    if isinstance(wd, dict):
        inputs = wd.get("inputs") or {}
        if isinstance(inputs, dict) and ("pull_request" in inputs or "head" in inputs):
            for req in ("pull_request", "head"):
                spec = inputs.get(req)
                if not isinstance(spec, dict) or spec.get("required") is not True:
                    raise AssertionError(
                        f"{name}: workflow_dispatch input {req!r} must have required: true"
                    )
            if "workflow_dispatch" not in group or "rust-dispatch-" not in group:
                raise AssertionError(
                    f"{name}: concurrency.group must isolate workflow_dispatch runs"
                )
            if "draft_pr_disallowed" not in raw_text or ".draft" not in raw_text:
                raise AssertionError(
                    f"{name}: workflow_dispatch must fail closed on draft pull requests"
                )
            if 'workflow_dispatch' not in raw_text or "pr_body_unread" not in raw_text:
                raise AssertionError(
                    f"{name}: workflow_dispatch must execute PR-only gates with fail-closed PR body read"
                )

    jobs = data.get("jobs")
    if not isinstance(jobs, dict) or not jobs:
        raise AssertionError(f"{name}: workflow missing jobs mapping")

    for job_name, job_cfg in jobs.items():
        if not isinstance(job_cfg, dict):
            raise AssertionError(f"{name}: job {job_name!r} must be a mapping")

        # (a2) Job-level write permissions rejected unless `# hygiene-allow-write: <reason>` (S3).
        job_perms = job_cfg.get("permissions")
        if job_perms is not None and _has_write_permission(job_perms):
            if not _has_allow_comment(raw_lines, job_name, ALLOW_WRITE_RE):
                raise AssertionError(
                    f"{name}: job {job_name!r} declares write permissions without # hygiene-allow-write: <reason>"
                )

        # (c) Non-reusable job must have integer timeout-minutes in 1..=60.
        if "uses" not in job_cfg:
            timeout = job_cfg.get("timeout-minutes")
            valid_timeout = isinstance(timeout, int) and not isinstance(timeout, bool) and 1 <= timeout <= 60
            if not valid_timeout and not _has_allow_comment(raw_lines, job_name, ALLOW_TIMEOUT_RE):
                raise AssertionError(
                    f"{name}: job {job_name!r} requires integer timeout-minutes in 1..=60, got {timeout!r}"
                )

        # (f) Pinned action SHAs and checkout persist-credentials: false.
        for step in job_cfg.get("steps") or []:
            if not isinstance(step, dict):
                continue
            uses = step.get("uses")
            if isinstance(uses, str) and not uses.startswith("./"):
                if "@" not in uses:
                    raise AssertionError(f"{name}: job {job_name!r} unpinned action {uses!r}")
                action_ref, ref = uses.rsplit("@", 1)
                if not SHA40_RE.fullmatch(ref):
                    raise AssertionError(
                        f"{name}: job {job_name!r} action {action_ref!r} must pin a 40-hex SHA, got {ref!r}"
                    )
                if action_ref == "actions/checkout":
                    with_cfg = step.get("with") or {}
                    if with_cfg.get("persist-credentials") is not False:
                        raise AssertionError(
                            f"{name}: job {job_name!r} actions/checkout must set persist-credentials: false"
                        )


def validate_repo_workflows(repo_root: Path) -> list[str]:
    wf_dir = repo_root / ".github" / "workflows"
    files = sorted(list(wf_dir.glob("*.yml")) + list(wf_dir.glob("*.yaml")))
    if not files:
        raise AssertionError(f"no workflow files found under {wf_dir}")
    checked: list[str] = []
    for f in files:
        validate_workflow_text(f.name, f.read_text(encoding="utf-8"))
        checked.append(f.name)
    return checked


MINIMAL_VALID_WF = """\
name: sample
on:
  push:
    branches: [main]
permissions:
  contents: read
concurrency:
  group: sample-${{ github.sha }}
  cancel-in-progress: ${{ github.event_name == 'pull_request' }}
jobs:
  check:
    runs-on: ubuntu-latest
    timeout-minutes: 15
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1
        with:
          persist-credentials: false
      - run: echo ok
"""


class WorkflowHygieneTest(unittest.TestCase):
    # spec: specs/ap/rsi.md#R5
    # spec: specs/ap/rsi.md#R1
    def test_live_lifecycle_platform_workflows_pass_hygiene(self) -> None:
        checked = validate_repo_workflows(REPO)
        self.assertIn("rust.yml", checked)

    # spec: specs/ap/rsi.md#R5
    def test_rejects_write_all_and_untagged_job_write_permissions(self) -> None:
        bad_top = MINIMAL_VALID_WF.replace("  contents: read", "write-all").replace("permissions:\nwrite-all", "permissions: write-all")
        with self.assertRaisesRegex(AssertionError, "top-level permissions must be read-only"):
            validate_workflow_text("bad-top.yml", bad_top)

        bad_job = MINIMAL_VALID_WF.replace(
            "    timeout-minutes: 15",
            "    permissions:\n      contents: write\n    timeout-minutes: 15",
        )
        with self.assertRaisesRegex(AssertionError, "write permissions without # hygiene-allow-write"):
            validate_workflow_text("bad-job.yml", bad_job)

        tagged_job = MINIMAL_VALID_WF.replace(
            "    timeout-minutes: 15",
            "    # hygiene-allow-write: publishes release artifact\n    permissions:\n      contents: write\n    timeout-minutes: 15",
        )
        validate_workflow_text("tagged-job.yml", tagged_job)

    # spec: specs/ap/rsi.md#R5
    def test_rejects_bare_push_missing_concurrency_and_bad_timeout(self) -> None:
        bare_push = MINIMAL_VALID_WF.replace("  push:\n    branches: [main]", "  push:")
        with self.assertRaisesRegex(AssertionError, "on.push must specify"):
            validate_workflow_text("bare-push.yml", bare_push)

        no_conc = MINIMAL_VALID_WF.replace(
            "concurrency:\n  group: sample-${{ github.sha }}\n  cancel-in-progress: ${{ github.event_name == 'pull_request' }}\n",
            "",
        )
        with self.assertRaisesRegex(AssertionError, "missing top-level concurrency"):
            validate_workflow_text("no-conc.yml", no_conc)

        no_timeout = MINIMAL_VALID_WF.replace("    timeout-minutes: 15\n", "")
        with self.assertRaisesRegex(AssertionError, "timeout-minutes"):
            validate_workflow_text("no-timeout.yml", no_timeout)

        bool_timeout = MINIMAL_VALID_WF.replace("timeout-minutes: 15", "timeout-minutes: true")
        with self.assertRaisesRegex(AssertionError, "timeout-minutes"):
            validate_workflow_text("bool-timeout.yml", bool_timeout)

    # spec: specs/ap/rsi.md#R5
    def test_allows_reusable_job_without_timeout_and_expr_cancel(self) -> None:
        reusable = MINIMAL_VALID_WF.replace(
            "    runs-on: ubuntu-latest\n    timeout-minutes: 15\n    steps:\n"
            "      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1\n"
            "        with:\n          persist-credentials: false\n      - run: echo ok\n",
            "    uses: org/repo/.github/workflows/shared.yml@3d3c42e5aac5ba805825da76410c181273ba90b1\n",
        )
        validate_workflow_text("reusable.yml", reusable)

    # spec: specs/ap/rsi.md#R5
    def test_rejects_unpinned_action_and_missing_persist_credentials_false(self) -> None:
        unpinned = MINIMAL_VALID_WF.replace("@3d3c42e5aac5ba805825da76410c181273ba90b1", "@v4")
        with self.assertRaisesRegex(AssertionError, "must pin a 40-hex SHA"):
            validate_workflow_text("unpinned.yml", unpinned)

        persist_true = MINIMAL_VALID_WF.replace("persist-credentials: false", "persist-credentials: true")
        with self.assertRaisesRegex(AssertionError, "persist-credentials: false"):
            validate_workflow_text("persist-true.yml", persist_true)

    # spec: specs/ap/rsi.md#R5
    def test_rejects_broken_workflow_dispatch_draft_guard(self) -> None:
        broken_wd = MINIMAL_VALID_WF.replace(
            "  push:\n    branches: [main]",
            "  push:\n    branches: [main]\n  workflow_dispatch:\n    inputs:\n"
            "      pull_request:\n        required: true\n        type: string\n"
            "      head:\n        required: true\n        type: string",
        )
        with self.assertRaisesRegex(AssertionError, "isolate workflow_dispatch"):
            validate_workflow_text("broken-wd.yml", broken_wd)

        # CLI --repo support check on a temp repo.
        with tempfile.TemporaryDirectory() as tmp:
            wf_dir = Path(tmp) / ".github" / "workflows"
            wf_dir.mkdir(parents=True)
            (wf_dir / "ok.yml").write_text(MINIMAL_VALID_WF, encoding="utf-8")
            self.assertEqual(validate_repo_workflows(Path(tmp)), ["ok.yml"])


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "--repo":
        parser = argparse.ArgumentParser()
        parser.add_argument("--repo", required=True, type=Path)
        args = parser.parse_args()
        checked = validate_repo_workflows(args.repo)
        print(f"workflow-hygiene: ok ({', '.join(checked)})")
    else:
        unittest.main()
