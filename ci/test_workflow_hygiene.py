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


def _strip_shell_comments(run_script: str) -> list[str]:
    return [
        ln.strip()
        for ln in run_script.splitlines()
        if ln.strip() and not ln.lstrip().startswith("#")
    ]


def _compute_non_comment_mask(raw_lines: list[str]) -> list[bool]:
    """Use PyYAML's real lexer (`yaml.scan`) to mask every line belonging to a scalar value.

    A line is masked if it falls inside a block/quoted scalar (`'`, `"`, `|`, `>`) or on a
    continuation line of a multiline plain scalar — so text inside YAML values can NEVER
    masquerade as a `# hygiene-allow-*: <reason>` comment.
    """
    mask = [False] * len(raw_lines)
    raw_text = "\n".join(raw_lines)
    for tok in yaml.scan(raw_text):
        if isinstance(tok, yaml.ScalarToken):
            start_ln = tok.start_mark.line
            end_ln = tok.end_mark.line
            # In PyYAML, a block scalar's end_mark has column == 0 when it terminates at the
            # start of the next line; exclude that line so a following genuine comment is visible.
            end_excl = end_ln if tok.end_mark.column == 0 else end_ln + 1
            if tok.style in ("|", ">"):
                for ln in range(start_ln, min(end_excl, len(mask))):
                    mask[ln] = True
            elif tok.style in ("'", '"') and end_ln > start_ln:
                for ln in range(start_ln + 1, min(end_excl, len(mask))):
                    mask[ln] = True
            elif tok.style is None and end_ln > start_ln:
                for ln in range(start_ln + 1, min(end_excl, len(mask))):
                    mask[ln] = True
    return mask


def _extract_unquoted_inline_comment(line: str) -> str | None:
    """Return the trailing `# ...` YAML comment outside single/double quotes, or None."""
    in_single = False
    in_double = False
    i = 0
    n = len(line)
    while i < n:
        ch = line[i]
        if in_double and ch == "\\" and i + 1 < n:
            i += 2
            continue
        if ch == "'" and not in_double:
            in_single = not in_single
        elif ch == '"' and not in_single:
            in_double = not in_double
        elif ch == "#" and not in_single and not in_double:
            if i == 0 or line[i - 1].isspace():
                return line[i:]
        i += 1
    return None


def _has_allow_comment(
    raw_lines: list[str],
    block_mask: list[bool],
    job_name: str,
    regex: re.Pattern[str],
) -> bool:
    """Return True only if a genuine YAML comment bound to `job_name` matches `regex`."""
    in_jobs = False
    job_idx: int | None = None
    for idx, line in enumerate(raw_lines):
        if block_mask[idx]:
            continue
        stripped = line.lstrip()
        if not line.startswith(" ") and line.startswith("jobs:"):
            in_jobs = True
            continue
        if in_jobs and line and not line.startswith(" ") and not stripped.startswith("#"):
            break
        if in_jobs:
            m = JOB_HEADER_RE.match(line)
            if m and m.group(1) == job_name:
                job_idx = idx
                break
    if job_idx is None:
        return False

    # 1. Inline comment on the job header line itself.
    hc = _extract_unquoted_inline_comment(raw_lines[job_idx])
    if hc and regex.search(hc):
        return True

    # 2. Contiguous standalone YAML comments immediately above the job header (never block scalars).
    k = job_idx - 1
    while k >= 0:
        if block_mask[k]:
            break
        s = raw_lines[k].strip()
        if not s:
            k -= 1
            continue
        if s.startswith("#"):
            if regex.search(s):
                return True
            k -= 1
            continue
        break

    # 3. Genuine YAML comments inside the job's own metadata (before `steps:`, outside block scalars).
    for idx in range(job_idx + 1, len(raw_lines)):
        if block_mask[idx]:
            continue
        line = raw_lines[idx]
        if line and not line.startswith(" "):
            break
        if JOB_HEADER_RE.match(line):
            break
        stripped = line.lstrip()
        if stripped.startswith("steps:"):
            break
        if stripped.startswith("#"):
            if regex.search(stripped):
                return True
            continue
        hc = _extract_unquoted_inline_comment(line)
        if hc and regex.search(hc):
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


def _check_action_uses(name: str, job_name: str, uses: object, with_cfg: object = None) -> None:
    if not isinstance(uses, str) or uses.startswith("./"):
        return
    if "@" not in uses:
        raise AssertionError(f"{name}: job {job_name!r} unpinned action {uses!r}")
    action_ref, ref = uses.rsplit("@", 1)
    if not SHA40_RE.fullmatch(ref):
        raise AssertionError(
            f"{name}: job {job_name!r} action {action_ref!r} must pin a 40-hex SHA, got {ref!r}"
        )
    if action_ref.lower() == "actions/checkout":
        cfg = with_cfg if isinstance(with_cfg, dict) else {}
        if cfg.get("persist-credentials") is not False:
            raise AssertionError(
                f"{name}: job {job_name!r} actions/checkout must set persist-credentials: false"
            )


def validate_workflow_text(name: str, raw_text: str) -> None:
    data = yaml.safe_load(raw_text)
    if not isinstance(data, dict):
        raise AssertionError(f"{name}: workflow YAML must be a mapping")
    raw_lines = raw_text.splitlines()
    block_mask = _compute_non_comment_mask(raw_lines)

    if "permissions" not in data:
        raise AssertionError(f"{name}: missing top-level permissions:")
    top_perms = data["permissions"]
    if not _is_read_only_permissions(top_perms):
        raise AssertionError(f"{name}: top-level permissions must be read-only/none, got {top_perms!r}")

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

    jobs = data.get("jobs")
    if not isinstance(jobs, dict) or not jobs:
        raise AssertionError(f"{name}: workflow missing jobs mapping")

    # A manual run only tests the branch it is started on: an input would be text a caller chooses.
    if triggers.get("workflow_dispatch"):
        raise AssertionError(f"{name}: workflow_dispatch must declare no inputs")

    for job_name, job_cfg in jobs.items():
        if not isinstance(job_cfg, dict):
            raise AssertionError(f"{name}: job {job_name!r} must be a mapping")

        job_perms = job_cfg.get("permissions")
        if job_perms is not None and _has_write_permission(job_perms):
            if not _has_allow_comment(raw_lines, block_mask, job_name, ALLOW_WRITE_RE):
                raise AssertionError(
                    f"{name}: job {job_name!r} declares write permissions without # hygiene-allow-write: <reason>"
                )

        if "uses" in job_cfg:
            _check_action_uses(name, job_name, job_cfg.get("uses"))
        else:
            timeout = job_cfg.get("timeout-minutes")
            valid_timeout = isinstance(timeout, int) and not isinstance(timeout, bool) and 1 <= timeout <= 60
            if not valid_timeout and not _has_allow_comment(raw_lines, block_mask, job_name, ALLOW_TIMEOUT_RE):
                raise AssertionError(
                    f"{name}: job {job_name!r} requires integer timeout-minutes in 1..=60, got {timeout!r}"
                )

        for step in job_cfg.get("steps") or []:
            if not isinstance(step, dict):
                continue
            _check_action_uses(name, job_name, step.get("uses"), step.get("with"))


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
    def test_rejects_write_all_block_scalar_tail_and_quoted_spoof(self) -> None:
        bad_top = MINIMAL_VALID_WF.replace("permissions:\n  contents: read", "permissions: write-all")
        with self.assertRaisesRegex(AssertionError, "top-level permissions must be read-only"):
            validate_workflow_text("bad-top.yml", bad_top)

        # Even as the VERY LAST line of the previous job's block scalar, it must NOT authorize next job.
        bleed_wf = """\
name: sample
on:
  push:
    branches: [main]
permissions:
  contents: read
concurrency:
  group: sample-${{ github.sha }}
  cancel-in-progress: true
jobs:
  first:
    runs-on: ubuntu-latest
    timeout-minutes: 10
    steps:
      - run: |
          echo ok
          # hygiene-allow-write: fake annotation at end of block scalar
  second:
    runs-on: ubuntu-latest
    permissions:
      contents: write
    timeout-minutes: 10
    steps:
      - run: echo bad
"""
        with self.assertRaisesRegex(AssertionError, "write permissions without # hygiene-allow-write"):
            validate_workflow_text("bleed.yml", bleed_wf)

        quoted_spoof = MINIMAL_VALID_WF.replace(
            "    timeout-minutes: 15",
            '    name: "fake\n      # hygiene-allow-write: multiline-quoted\n      "\n    permissions:\n      contents: write\n    timeout-minutes: 15',
        )
        with self.assertRaisesRegex(AssertionError, "write permissions without # hygiene-allow-write"):
            validate_workflow_text("quoted.yml", quoted_spoof)

        tagged_job = MINIMAL_VALID_WF.replace(
            "  check:\n",
            "  prep:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    steps:\n      - name: The engine's \"quoted\" steps\n        run: |\n          echo prep\n  # hygiene-allow-write: publishes release artifact\n  check:\n",
        ).replace(
            "    timeout-minutes: 15",
            "    permissions:\n      contents: write\n    timeout-minutes: 15",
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
    def test_reusable_job_sha_pinning_and_case_insensitive_checkout(self) -> None:
        reusable_ok = MINIMAL_VALID_WF.replace(
            "    runs-on: ubuntu-latest\n    timeout-minutes: 15\n    steps:\n"
            "      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1\n"
            "        with:\n          persist-credentials: false\n      - run: echo ok\n",
            "    uses: org/repo/.github/workflows/shared.yml@3d3c42e5aac5ba805825da76410c181273ba90b1\n",
        )
        validate_workflow_text("reusable-ok.yml", reusable_ok)

        reusable_unpinned = reusable_ok.replace(
            "@3d3c42e5aac5ba805825da76410c181273ba90b1",
            "@main",
        )
        with self.assertRaisesRegex(AssertionError, "must pin a 40-hex SHA"):
            validate_workflow_text("reusable-unpinned.yml", reusable_unpinned)

        unpinned_step = MINIMAL_VALID_WF.replace("@3d3c42e5aac5ba805825da76410c181273ba90b1", "@v4")
        with self.assertRaisesRegex(AssertionError, "must pin a 40-hex SHA"):
            validate_workflow_text("unpinned.yml", unpinned_step)

        mixed_case_checkout = MINIMAL_VALID_WF.replace(
            "actions/checkout@", "Actions/Checkout@"
        ).replace("persist-credentials: false", "persist-credentials: true")
        with self.assertRaisesRegex(AssertionError, "persist-credentials: false"):
            validate_workflow_text("mixed-case.yml", mixed_case_checkout)

    # spec: specs/ap/rsi.md#R5
    def test_admits_a_manual_run_without_inputs_and_rejects_one_with_an_input(self) -> None:
        plain = MINIMAL_VALID_WF.replace(
            "  push:\n    branches: [main]",
            "  push:\n    branches: [main]\n  workflow_dispatch:",
        )
        validate_workflow_text("plain-wd.yml", plain)
        with_input = plain.replace("  workflow_dispatch:", "  workflow_dispatch:\n    inputs:\n      head:\n        type: string")
        self.assertNotEqual(with_input, plain)
        with self.assertRaisesRegex(AssertionError, "must declare no inputs"):
            validate_workflow_text("input-wd.yml", with_input)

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
