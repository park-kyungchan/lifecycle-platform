#!/usr/bin/env python3
"""Unit tests for scripts/ap-rsi-seam-audit (Wave 21 PR-3, Unit 21.4).

Traces `specs/ap/rsi.md#R3` (hardened Dismissal Memory on `finding`) and
`specs/ap/rsi.md#R4` (measurable stopping rules, canonical ID, exact post-filter,
and cost proxy telemetry).
"""
from __future__ import annotations

import hashlib
import importlib.machinery
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "ap-rsi-seam-audit"
RSI_SPEC = ROOT / "specs" / "ap" / "rsi.md"
ADHOC_WRAPPER = ROOT / "scripts" / "ap-adhoc-run"

PREAMBLE_BLOCK_RE = re.compile(
    r"```text adversarial-preamble-v1\n(.*?)\n```", re.DOTALL
)

# Fixed SHA-256 hash test vector promised by specs/ap/rsi.md#R3.
# payload = b"config-consumer\x00host/etc/agent-platform/policy.json\x00content/skills/agy-print/scripts/agy-pick\x00unused knob foo"
FIXED_CLAIM_AXIS = "config-consumer"
FIXED_CLAIM_ANCHOR = "host/etc/agent-platform/policy.json"
FIXED_CLAIM_COUNTERPART = "content/skills/agy-print/scripts/agy-pick"
FIXED_CLAIM_RAW = "  Unused   Knob\t\nFOO  "
FIXED_CLAIM_NORMALIZED = "unused knob foo"
FIXED_CLAIM_SHA16 = hashlib.sha256(
    f"{FIXED_CLAIM_AXIS}\0{FIXED_CLAIM_ANCHOR}\0{FIXED_CLAIM_COUNTERPART}\0{FIXED_CLAIM_NORMALIZED}".encode(
        "utf-8"
    )
).hexdigest()[:16]


def _load_mod():
    loader = importlib.machinery.SourceFileLoader("ap_rsi_seam_audit_mod", str(SCRIPT))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    assert spec is not None
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _git(repo: Path, *args: str) -> str:
    env = {
        **os.environ,
        "GIT_AUTHOR_NAME": "Test",
        "GIT_AUTHOR_EMAIL": "test@example.invalid",
        "GIT_COMMITTER_NAME": "Test",
        "GIT_COMMITTER_EMAIL": "test@example.invalid",
    }
    proc = subprocess.run(
        ["git", "-C", str(repo), *args],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
        check=True,
    )
    return proc.stdout.decode("utf-8", "replace").strip()


def _commit_file(repo: Path, rel: str, content: str, msg: str) -> str:
    target = repo / rel
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(content, encoding="utf-8")
    _git(repo, "add", rel)
    _git(repo, "commit", "-q", "-m", msg)
    return _git(repo, "rev-parse", "HEAD")


def _make_fake_ont(path: Path, findings: list[dict], log_rows: dict[str, dict]) -> Path:
    data_file = path.with_suffix(".json")
    data_file.write_text(
        json.dumps({"findings": findings, "log_rows": log_rows}),
        encoding="utf-8",
    )
    body = f"""#!/usr/bin/env python3
import json, sys
store = json.loads({str(data_file)!r} and open({str(data_file)!r}, encoding="utf-8").read())
subcmd = sys.argv[1] if len(sys.argv) > 1 else ""
req = json.loads(sys.stdin.read() or "{{}}")
if subcmd == "search":
    assert req.get("object_type") == "finding"
    print(json.dumps({{
        "status": "ok",
        "result": {{"objects": store["findings"], "continuation": None}},
    }}))
elif subcmd == "log":
    aid = req.get("action_id", "")
    row = store["log_rows"].get(aid)
    rows = [row] if row else []
    print(json.dumps({{"status": "ok", "result": {{"rows": rows}}}}))
else:
    sys.exit(2)
"""
    path.write_text(body, encoding="utf-8")
    path.chmod(0o755)
    return path


def _make_finding(
    finding_id: str,
    *,
    state: str = "closed",
    reason: str = "",
    source_revision: str = "act-rq-testclose1",
    summary: str = "test finding",
) -> dict:
    return {
        "id": {
            "object_type": "finding",
            "namespace": {"account": "root", "instance": "vps://test"},
            "native_key": finding_id,
        },
        "head": {
            "source_revision": source_revision,
            "fields": {
                "state": {"kind": "value", "value": state},
                "reason": {"kind": "value", "value": reason},
                "summary": {"kind": "value", "value": summary},
            },
        },
    }


def _make_log_row(
    action_id: str,
    finding_id: str,
    *,
    role: str = "lead",
    action_type: str = "close_finding",
    outcome: str = "applied",
) -> dict:
    actor = {"principal": "uid:0", "actor_trust": "uid"}
    if role:
        actor["role"] = role
    return {
        "action_id": action_id,
        "action_type": action_type,
        "outcome": outcome,
        "actor": actor,
        "edits": [
            {
                "change": "update",
                "id": {
                    "object_type": "finding",
                    "namespace": {"account": "root", "instance": "vps://test"},
                    "native_key": finding_id,
                },
            }
        ],
    }


def _init_scratch_repo(tmpdir: Path) -> tuple[Path, str]:
    repo = tmpdir / "repo"
    repo.mkdir()
    _git(repo, "init", "-q", "-b", "main")
    spec_text = RSI_SPEC.read_text(encoding="utf-8")
    adhoc_text = ADHOC_WRAPPER.read_text(encoding="utf-8")
    _commit_file(repo, "specs/ap/rsi.md", spec_text, "add rsi spec")
    _commit_file(repo, "scripts/ap-adhoc-run", adhoc_text, "add adhoc wrapper")
    _commit_file(
        repo,
        "host/etc/agent-platform/policy.json",
        json.dumps({"quota_routing": {"capacity": 1}}) + "\n",
        "add policy",
    )
    _commit_file(
        repo,
        "content/skills/agy-print/scripts/agy-pick",
        "#!/usr/bin/env python3\n# v1\n",
        "add agy-pick",
    )
    _commit_file(
        repo,
        "content/skills/claude-print/scripts/claude-pick",
        "#!/usr/bin/env python3\n# v1\n",
        "add claude-pick",
    )
    rev = _git(repo, "rev-parse", "HEAD")
    return repo, rev


class RsiSeamAuditTest(unittest.TestCase):
    def setUp(self) -> None:
        self.mod = _load_mod()
        self.t = Path(tempfile.mkdtemp(prefix="test-rsi-seam-audit-"))
        self.addCleanup(shutil.rmtree, self.t, True)

    # spec: specs/ap/rsi.md#R3
    def test_fixed_claim_hash_vector_and_normalization(self) -> None:
        self.assertEqual(self.mod.normalize_claim(FIXED_CLAIM_RAW), FIXED_CLAIM_NORMALIZED)
        self.assertEqual(
            self.mod.compute_claim_hash(
                FIXED_CLAIM_AXIS, FIXED_CLAIM_ANCHOR, FIXED_CLAIM_COUNTERPART, FIXED_CLAIM_RAW
            ),
            FIXED_CLAIM_SHA16,
        )
        # Hardcoded regression pin (never drifts silently).
        self.assertEqual(FIXED_CLAIM_SHA16, "2f226ae84b3336c0")
        # Whitespace/case changes yield identical fingerprint.
        self.assertEqual(
            self.mod.compute_claim_hash(
                FIXED_CLAIM_AXIS, FIXED_CLAIM_ANCHOR, FIXED_CLAIM_COUNTERPART, "unused knob foo"
            ),
            FIXED_CLAIM_SHA16,
        )
        # Changing axis or path changes fingerprint.
        self.assertNotEqual(
            self.mod.compute_claim_hash(
                "spec-runtime", FIXED_CLAIM_ANCHOR, FIXED_CLAIM_COUNTERPART, "unused knob foo"
            ),
            FIXED_CLAIM_SHA16,
        )

    # spec: specs/ap/rsi.md#R4
    def test_non_dry_run_refused_and_no_correction_mine(self) -> None:
        proc = subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), "seam-scan", "--axis", "config-consumer"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        self.assertEqual(proc.returncode, 2)
        err = json.loads(proc.stderr.decode("utf-8"))
        self.assertEqual(err["error"], "live_scan_deferred_until_wave22")

        proc_mine = subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), "correction-mine"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        self.assertNotEqual(proc_mine.returncode, 0)

    # spec: specs/ap/rsi.md#R4
    def test_all_four_axes_dry_run_on_live_repo_within_budget(self) -> None:
        # Use a non-existent ont binary so tests stay hermetic and offline.
        runs_dir = self.t / "runs"
        for axis in self.mod.VALID_AXES:
            proc = subprocess.run(
                [
                    sys.executable,
                    "-I",
                    "-B",
                    str(SCRIPT),
                    "seam-scan",
                    "--axis",
                    axis,
                    "--dry-run",
                    "--runs-dir",
                    str(runs_dir),
                    "--ont-bin",
                    str(self.t / "missing-ont"),
                ],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            self.assertEqual(proc.returncode, 0, f"axis {axis} failed: {proc.stderr.decode()}")
            art = json.loads(proc.stdout.decode("utf-8"))
            self.assertTrue(art["dry_run"])
            self.assertFalse(art["is_stage2_cross_family_review"])
            self.assertEqual(art["source_mode"], "committed_rev_blobs")
            self.assertRegex(art["scanned_rev"], r"^[0-9a-f]{40}$")
            self.assertEqual(art["output_bytes"], 0)
            self.assertEqual(art["cost_proxy_bytes"], art["prompt_bytes"])
            self.assertLessEqual(art["slice_bytes"], art["max_slice_bytes"])
            self.assertLessEqual(art["prompt_bytes"], art["max_agy_prompt_bytes"])
            self.assertTrue(art["finding_id_prefix"].startswith(f"rsi:{axis}:"))
            self.assertEqual(art["findings"], [])
            self.assertEqual(
                art["planned_command_template"],
                "ap-adhoc-run --lane execution_order --role rsi_seam_scan --task review",
            )
            self.assertNotIn("--max-findings", art["planned_command_template"])
            self.assertNotIn("--min-confidence", art["planned_command_template"])
            self.assertNotIn("--target-artifact", art["planned_command_template"])
            self.assertNotIn("--author-family", art["planned_command_template"])
            self.assertEqual(art["planned_scan_params"], {"max_findings": 3, "min_confidence": 0.8})
            self.assertEqual(art["dismissal_store_status"], "ont_unavailable")
            self.assertEqual(art["stopping_rules"]["walk_min_sample_size"], 12)
            self.assertTrue(Path(art["artifact_path"]).is_file())

    # spec: specs/ap/rsi.md#R4
    def test_axis_slices_include_timers_body_and_metrics_schema(self) -> None:
        rev = self.mod.resolve_scanned_rev(ROOT)
        tree_paths = self.mod.git_list_tree(ROOT, rev)
        _, mut_bytes = self.mod._collect_axis_slices(ROOT, rev, "mutator-detector", tree_paths)
        self.assertIn(b'("ap-deliver", 600)', mut_bytes)
        self.assertIn(b"StoreBackend::Pg", mut_bytes)
        # Full units() lifecycle body from deliver.rs (PG backend condition + disable --now).
        self.assertIn(b"const PG_ARCHIVE_TIMER", mut_bytes)
        self.assertIn(b"matches!(store_backend, StoreBackend::Pg | StoreBackend::Unknown)", mut_bytes)
        self.assertIn(b'systemctl(s, &["disable", "--now", &r.name])', mut_bytes)
        # Verify the actual committed/current schema extractor captures STOPPING_RULES_SCHEMA.
        schema_bytes = self.mod._extract_metrics_schema_slice(SCRIPT.read_bytes())
        self.assertIn(b"STOPPING_RULES_SCHEMA", schema_bytes)
        self.assertIn(b"AUDIT_METRICS_SCHEMA", schema_bytes)
        self.assertIn(b"walk_min_sample_size", schema_bytes)
        self.assertIn(b"cost_proxy_formula", schema_bytes)

    # spec: specs/ap/rsi.md#R4
    def test_rust_fn_extractor_handles_char_literals_block_comments_raw_strings_and_eof(self) -> None:
        sample = (
            b"fn demo<'a>(x: &'a str) {\n"
            b"    let brace = '}';\n"
            b"    let esc = '\\'';\n"
            b"    let ok = '\\''<'}';\n"
            b"    /* } /* nested } */ } */\n"
            b"    let raw = r#\"}\n"
            b"}\"#;\n"
            b"    let craw = cr#\"\"\"#;\n"
            + b"    eat!(r#cr\"\\\"}\");\n"
            + "    eat!(r#e\u0301cr\"\\\"}\");\n".encode("utf-8")
            + b"    let tail_marker = 42;\n"
            b"}\n"
            b"fn next_fn() {}\n"
        )
        out, trunc = self.mod._extract_rust_fn_block(sample, re.compile(r"^fn demo"), max_bytes=4096)
        self.assertFalse(trunc)
        self.assertIn(b"tail_marker = 42", out)
        self.assertNotIn(b"next_fn", out)

        # Unclosed function at EOF reports truncated=True.
        unclosed = b"fn broken() {\n    let x = 1;\n"
        _, trunc_u = self.mod._extract_rust_fn_block(unclosed, re.compile(r"^fn broken"), max_bytes=4096)
        self.assertTrue(trunc_u)

    # spec: specs/ap/rsi.md#R4
    def test_repeat_dry_runs_generate_unique_trace_and_artifact_paths(self) -> None:
        runs_dir = self.t / "repeat-runs"
        art1 = self.mod.run_seam_scan(
            repo=ROOT,
            axis="config-consumer",
            dry_run=True,
            runs_dir=runs_dir,
            max_findings=3,
            min_confidence=0.80,
            ont_bin=str(self.t / "missing-ont"),
        )
        art2 = self.mod.run_seam_scan(
            repo=ROOT,
            axis="config-consumer",
            dry_run=True,
            runs_dir=runs_dir,
            max_findings=3,
            min_confidence=0.80,
            ont_bin=str(self.t / "missing-ont"),
        )
        self.assertNotEqual(art1["trace_id"], art2["trace_id"])
        self.assertNotEqual(art1["artifact_path"], art2["artifact_path"])
        self.assertTrue(Path(art1["artifact_path"]).is_file())
        self.assertTrue(Path(art2["artifact_path"]).is_file())

    # spec: specs/ap/rsi.md#R3
    def test_dirty_working_tree_ignored_committed_blob_only(self) -> None:
        repo, base_rev = _init_scratch_repo(self.t)
        policy_file = repo / "host/etc/agent-platform/policy.json"
        committed_bytes = policy_file.read_bytes()
        committed_sha = hashlib.sha256(committed_bytes).hexdigest()

        # Dirty working tree with extra content that must NOT be read.
        policy_file.write_text('{"dirty": "should_not_appear"}\n', encoding="utf-8")

        art = self.mod.run_seam_scan(
            repo=repo,
            axis="config-consumer",
            dry_run=True,
            runs_dir=None,
            max_findings=3,
            min_confidence=0.80,
            ont_bin=str(self.t / "missing-ont"),
        )
        self.assertEqual(art["scanned_rev"], base_rev)
        entry = next(f for f in art["packed_files"] if f["path"] == "host/etc/agent-platform/policy.json")
        self.assertEqual(entry["sha256"], committed_sha)
        self.assertEqual(entry["bytes"], len(committed_bytes))

    # spec: specs/ap/rsi.md#R3
    def test_concurrent_head_advance_uses_single_immutable_scanned_rev(self) -> None:
        repo, rev1 = _init_scratch_repo(self.t)
        rev1_policy_sha = hashlib.sha256(
            (repo / "host/etc/agent-platform/policy.json").read_bytes()
        ).hexdigest()

        orig_list_tree = self.mod.git_list_tree
        advanced = {"done": False, "rev2": ""}

        def advancing_list_tree(r: Path, scanned_rev: str) -> list[str]:
            res = orig_list_tree(r, scanned_rev)
            if not advanced["done"]:
                advanced["done"] = True
                # Advance HEAD mid-scan AND modify the anchor file on rev2.
                advanced["rev2"] = _commit_file(
                    r,
                    "host/etc/agent-platform/policy.json",
                    json.dumps({"quota_routing": {"capacity": 999}}) + "\n",
                    "advance head mid-scan",
                )
            return res

        trailer = (
            f"RSI-DISMISS: axis=config-consumer "
            f"anchor={FIXED_CLAIM_ANCHOR}@{rev1} "
            f"counterpart={FIXED_CLAIM_COUNTERPART} "
            f"claim={FIXED_CLAIM_SHA16} reason=by-design"
        )
        ont_bin = _make_fake_ont(
            self.t / "fake-ont",
            [_make_finding("f-imm", state="closed", reason=trailer, source_revision="act-rq-imm")],
            {"act-rq-imm": _make_log_row("act-rq-imm", "f-imm", role="lead")},
        )

        self.mod.git_list_tree = advancing_list_tree
        try:
            art = self.mod.run_seam_scan(
                repo=repo,
                axis="config-consumer",
                dry_run=True,
                runs_dir=None,
                max_findings=3,
                min_confidence=0.80,
                ont_bin=str(ont_bin),
            )
        finally:
            self.mod.git_list_tree = orig_list_tree

        self.assertTrue(advanced["done"])
        self.assertNotEqual(advanced["rev2"], rev1)
        # Entire scan remained pinned to rev1: blob hash, active dismissal, and scanned_rev.
        self.assertEqual(art["scanned_rev"], rev1)
        entry = next(f for f in art["packed_files"] if f["path"] == FIXED_CLAIM_ANCHOR)
        self.assertEqual(entry["sha256"], rev1_policy_sha)
        self.assertEqual(len(art["active_dismissals"]), 1)
        self.assertEqual(art["expired_dismissals_count"], 0)

    # spec: specs/ap/rsi.md#R3
    def test_dismissal_validation_ancestor_expiry_and_dedup(self) -> None:
        repo, base_rev = _init_scratch_repo(self.t)

        # Create a side branch commit that is NOT an ancestor of main.
        _git(repo, "checkout", "-q", "-b", "side")
        side_rev = _commit_file(repo, "side-only.txt", "unrelated\n", "side branch commit")
        _git(repo, "checkout", "-q", "main")

        # Advance main touching counterpart ONLY to verify both-path expiry.
        anchor_before_counterpart = _git(repo, "rev-parse", "HEAD")
        _commit_file(
            repo,
            FIXED_CLAIM_COUNTERPART,
            "#!/usr/bin/env python3\n# v2 changed counterpart\n",
            "change counterpart",
        )
        head_rev = _git(repo, "rev-parse", "HEAD")

        # Active dismissal anchored at head_rev (neither anchor nor counterpart modified after head_rev).
        active_trailer = (
            f"RSI-DISMISS: axis=config-consumer "
            f"anchor={FIXED_CLAIM_ANCHOR}@{head_rev} "
            f"counterpart={FIXED_CLAIM_COUNTERPART} "
            f"claim={FIXED_CLAIM_SHA16} reason=false-positive"
        )
        # Duplicate 4-tuple (different finding ID, different reason) must dedup to 1.
        dup_trailer = (
            f"RSI-DISMISS: axis=config-consumer "
            f"anchor={FIXED_CLAIM_ANCHOR}@{head_rev} "
            f"counterpart={FIXED_CLAIM_COUNTERPART} "
            f"claim={FIXED_CLAIM_SHA16} reason=by-design"
        )
        # Expired because counterpart changed between anchor_before_counterpart and head_rev.
        expired_counterpart_trailer = (
            f"RSI-DISMISS: axis=config-consumer "
            f"anchor={FIXED_CLAIM_ANCHOR}@{anchor_before_counterpart} "
            f"counterpart={FIXED_CLAIM_COUNTERPART} "
            f"claim=1111111111111111 reason=wontfix"
        )
        # Non-ancestor side-branch commit must be rejected.
        non_anc_trailer = (
            f"RSI-DISMISS: axis=config-consumer "
            f"anchor={FIXED_CLAIM_ANCHOR}@{side_rev} "
            f"counterpart={FIXED_CLAIM_COUNTERPART} "
            f"claim=2222222222222222 reason=duplicate"
        )
        # Unknown 40-hex commit must be rejected.
        unknown_sha = "deadbeef" * 5
        unknown_trailer = (
            f"RSI-DISMISS: axis=config-consumer "
            f"anchor={FIXED_CLAIM_ANCHOR}@{unknown_sha} "
            f"counterpart={FIXED_CLAIM_COUNTERPART} "
            f"claim=3333333333333333 reason=wontfix"
        )
        # Short SHA & traversal path & leading '-' must be rejected.
        bad_short = (
            f"RSI-DISMISS: axis=config-consumer "
            f"anchor={FIXED_CLAIM_ANCHOR}@deadbeef "
            f"counterpart={FIXED_CLAIM_COUNTERPART} "
            f"claim=4444444444444444 reason=wontfix"
        )
        bad_trav = (
            f"RSI-DISMISS: axis=config-consumer "
            f"anchor=../etc/passwd@{head_rev} "
            f"counterpart={FIXED_CLAIM_COUNTERPART} "
            f"claim=5555555555555555 reason=wontfix"
        )
        bad_dash = (
            f"RSI-DISMISS: axis=config-consumer "
            f"anchor=--upload-pack@{head_rev} "
            f"counterpart={FIXED_CLAIM_COUNTERPART} "
            f"claim=6666666666666666 reason=wontfix"
        )
        # Open finding must be ignored.
        open_trailer = (
            f"RSI-DISMISS: axis=config-consumer "
            f"anchor={FIXED_CLAIM_ANCHOR}@{head_rev} "
            f"counterpart={FIXED_CLAIM_COUNTERPART} "
            f"claim=7777777777777777 reason=by-design"
        )
        # Closed by watch (non-Lead/human) must be rejected.
        watch_trailer = (
            f"RSI-DISMISS: axis=config-consumer "
            f"anchor={FIXED_CLAIM_ANCHOR}@{head_rev} "
            f"counterpart={FIXED_CLAIM_COUNTERPART} "
            f"claim=8888888888888888 reason=by-design"
        )
        # Closed with missing role must fail closed.
        norole_trailer = (
            f"RSI-DISMISS: axis=config-consumer "
            f"anchor={FIXED_CLAIM_ANCHOR}@{head_rev} "
            f"counterpart={FIXED_CLAIM_COUNTERPART} "
            f"claim=9999999999999999 reason=by-design"
        )
        # Closed with disallowed 'owner' role (R3 permits Lead/human only) must fail closed.
        owner_trailer = (
            f"RSI-DISMISS: axis=config-consumer "
            f"anchor={FIXED_CLAIM_ANCHOR}@{head_rev} "
            f"counterpart={FIXED_CLAIM_COUNTERPART} "
            f"claim=aaaaaaaaaaaaaaaa reason=by-design"
        )
        # Closed with mismatched edit namespace must fail closed (NB2 full Id equality).
        badns_trailer = (
            f"RSI-DISMISS: axis=config-consumer "
            f"anchor={FIXED_CLAIM_ANCHOR}@{head_rev} "
            f"counterpart={FIXED_CLAIM_COUNTERPART} "
            f"claim=bbbbbbbbbbbbbbbb reason=by-design"
        )

        bad_ns_row = _make_log_row("act-rq-13", "f-badns", role="lead")
        bad_ns_row["edits"][0]["id"]["namespace"] = {"account": "other", "instance": "vps://other"}

        findings = [
            _make_finding("f-active", reason=f"INJECTED_FREE_TEXT_SHOULD_NOT_APPEAR\n{active_trailer}", source_revision="act-rq-1"),
            _make_finding("f-dup", reason=dup_trailer, source_revision="act-rq-2"),
            _make_finding("f-exp-cp", reason=expired_counterpart_trailer, source_revision="act-rq-3"),
            _make_finding("f-non-anc", reason=non_anc_trailer, source_revision="act-rq-4"),
            _make_finding("f-unknown", reason=unknown_trailer, source_revision="act-rq-5"),
            _make_finding("f-bad-short", reason=bad_short, source_revision="act-rq-6"),
            _make_finding("f-bad-trav", reason=bad_trav, source_revision="act-rq-7"),
            _make_finding("f-bad-dash", reason=bad_dash, source_revision="act-rq-8"),
            _make_finding("f-open", state="open", reason=open_trailer, source_revision="act-rq-9"),
            _make_finding("f-watch", reason=watch_trailer, source_revision="act-rq-10"),
            _make_finding("f-norole", reason=norole_trailer, source_revision="act-rq-11"),
            _make_finding("f-owner", reason=owner_trailer, source_revision="act-rq-12"),
            _make_finding("f-badns", reason=badns_trailer, source_revision="act-rq-13"),
        ]
        log_rows = {
            "act-rq-1": _make_log_row("act-rq-1", "f-active", role="lead"),
            "act-rq-2": _make_log_row("act-rq-2", "f-dup", role="human"),
            "act-rq-3": _make_log_row("act-rq-3", "f-exp-cp", role="lead"),
            "act-rq-4": _make_log_row("act-rq-4", "f-non-anc", role="lead"),
            "act-rq-5": _make_log_row("act-rq-5", "f-unknown", role="lead"),
            "act-rq-6": _make_log_row("act-rq-6", "f-bad-short", role="lead"),
            "act-rq-7": _make_log_row("act-rq-7", "f-bad-trav", role="lead"),
            "act-rq-8": _make_log_row("act-rq-8", "f-bad-dash", role="lead"),
            "act-rq-9": _make_log_row("act-rq-9", "f-open", role="lead"),
            "act-rq-10": _make_log_row("act-rq-10", "f-watch", role="watch"),
            "act-rq-11": _make_log_row("act-rq-11", "f-norole", role=""),
            "act-rq-12": _make_log_row("act-rq-12", "f-owner", role="owner"),
            "act-rq-13": bad_ns_row,
        }
        ont_bin = _make_fake_ont(self.t / "fake-ont-val", findings, log_rows)

        art = self.mod.run_seam_scan(
            repo=repo,
            axis="config-consumer",
            dry_run=True,
            runs_dir=None,
            max_findings=3,
            min_confidence=0.80,
            ont_bin=str(ont_bin),
        )
        self.assertEqual(art["dismissal_store_status"], "ok")
        self.assertEqual(len(art["active_dismissals"]), 1)
        self.assertEqual(art["active_dismissals"][0]["claim"], FIXED_CLAIM_SHA16)
        self.assertEqual(art["expired_dismissals_count"], 1)
        self.assertEqual(art["rejected_non_ancestor_dismissals_count"], 1)
        self.assertEqual(art["rejected_invalid_dismissals_count"], 4)  # unknown + short + trav + dash
        self.assertEqual(art["rejected_untrusted_actor_dismissals_count"], 4)  # watch + norole + owner + badns

        # Ensure zero free text leaks into rendered dismissal block.
        rendered = self.mod.render_dismissal_block(art["active_dismissals"])
        self.assertNotIn("INJECTED_FREE_TEXT_SHOULD_NOT_APPEAR", rendered)
        self.assertIn(f"claim={FIXED_CLAIM_SHA16}", rendered)

        # Anchor-only change also expires (both-path expiry).
        _commit_file(
            repo,
            FIXED_CLAIM_ANCHOR,
            json.dumps({"quota_routing": {"capacity": 2}}) + "\n",
            "change anchor",
        )
        art2 = self.mod.run_seam_scan(
            repo=repo,
            axis="config-consumer",
            dry_run=True,
            runs_dir=None,
            max_findings=3,
            min_confidence=0.80,
            ont_bin=str(ont_bin),
        )
        self.assertEqual(len(art2["active_dismissals"]), 0)
        # f-active, f-dup, and f-exp-cp are all expired before 4-tuple dedup.
        self.assertEqual(art2["expired_dismissals_count"], 3)

    # spec: specs/ap/rsi.md#R3
    def test_end_of_options_and_path_safety(self) -> None:
        self.assertFalse(self.mod.is_safe_repo_path("--option"))
        self.assertFalse(self.mod.is_safe_repo_path("../escape"))
        self.assertFalse(self.mod.is_safe_repo_path("a/../b"))
        self.assertFalse(self.mod.is_safe_repo_path("a..b"))
        self.assertFalse(self.mod.is_safe_repo_path("/abs/path"))
        self.assertFalse(self.mod.is_safe_repo_path("a\\b"))
        self.assertFalse(self.mod.is_safe_repo_path("bad\x00path"))
        self.assertTrue(self.mod.is_safe_repo_path("host/etc/agent-platform/policy.json"))

        repo, rev = _init_scratch_repo(self.t)
        self.assertIsNone(
            self.mod.git_both_path_change_count(repo, rev, rev, "--all", FIXED_CLAIM_COUNTERPART)
        )
        self.assertFalse(self.mod.git_is_ancestor(repo, "--all", rev))

    # spec: specs/ap/rsi.md#R4
    def test_exact_client_side_id_post_filter_and_acceptance(self) -> None:
        target = "rsi:config-consumer:abc123def456:1"
        prefix_collision = "rsi:config-consumer:abc123def456:10"
        objs = [
            _make_finding(prefix_collision, state="closed", reason="not target"),
            _make_finding(target, state="open", reason="valid catch"),
        ]
        filtered = self.mod.filter_exact_finding_id(objs, target)
        self.assertEqual([o["id"]["native_key"] for o in filtered], [target])
        self.assertTrue(self.mod.is_finding_accepted(objs, target))
        self.assertFalse(self.mod.is_finding_accepted(objs, "rsi:config-consumer:abc123def456:2"))

        head_sha = "a" * 40
        dismissed_objs = [
            _make_finding(
                target,
                state="closed",
                reason=(
                    f"RSI-DISMISS: axis=config-consumer "
                    f"anchor={FIXED_CLAIM_ANCHOR}@{head_sha} "
                    f"counterpart={FIXED_CLAIM_COUNTERPART} "
                    f"claim={FIXED_CLAIM_SHA16} reason=false-positive"
                ),
            )
        ]
        self.assertFalse(self.mod.is_finding_accepted(dismissed_objs, target))

    # spec: specs/ap/rsi.md#R4
    def test_preamble_parity_and_drift_refusal(self) -> None:
        repo, _ = _init_scratch_repo(self.t)
        tree = set(self.mod.git_list_tree(repo, self.mod.resolve_scanned_rev(repo)))
        text, sha, max_bytes = self.mod.load_canonical_preamble_and_budget(
            repo, self.mod.resolve_scanned_rev(repo), tree
        )
        m = PREAMBLE_BLOCK_RE.search(RSI_SPEC.read_text(encoding="utf-8"))
        self.assertIsNotNone(m)
        self.assertEqual(text, m.group(1).rstrip("\n"))
        self.assertEqual(sha, hashlib.sha256(text.encode("utf-8")).hexdigest())
        self.assertEqual(max_bytes, 120 * 1024)

        # Mutate scripts/ap-adhoc-run preamble to force drift refusal.
        drifted = ADHOC_WRAPPER.read_text(encoding="utf-8").replace(
            "Neutral-framing gate (Phase 0):", "Drifted framing gate:"
        )
        new_rev = _commit_file(repo, "scripts/ap-adhoc-run", drifted, "drift preamble")
        with self.assertRaises(self.mod.AuditError) as ctx:
            self.mod.load_canonical_preamble_and_budget(repo, new_rev, tree)
        self.assertEqual(ctx.exception.code, "preamble_drift")

    # spec: specs/ap/rsi.md#R4
    def test_missing_canonical_wrapper_and_unparseable_budget_fail_closed(self) -> None:
        # 1. Missing scripts/ap-adhoc-run fails closed.
        repo1 = self.t / "repo-no-adhoc"
        repo1.mkdir()
        _git(repo1, "init", "-q", "-b", "main")
        rev1 = _commit_file(repo1, "specs/ap/rsi.md", RSI_SPEC.read_text(encoding="utf-8"), "spec only")
        tree1 = set(self.mod.git_list_tree(repo1, rev1))
        with self.assertRaises(self.mod.AuditError) as ctx1:
            self.mod.load_canonical_preamble_and_budget(repo1, rev1, tree1)
        self.assertEqual(ctx1.exception.code, "preamble_source_missing")

        # 2. Unparseable MAX_AGY_PROMPT_BYTES fails closed (no silent 120*1024 fallback).
        sub2 = self.t / "sub2"
        sub2.mkdir()
        repo2, _ = _init_scratch_repo(sub2)
        bad_budget = ADHOC_WRAPPER.read_text(encoding="utf-8").replace(
            "MAX_AGY_PROMPT_BYTES = 120 * 1024", "MAX_AGY_PROMPT_BYTES = int('122880')"
        )
        rev2 = _commit_file(repo2, "scripts/ap-adhoc-run", bad_budget, "dynamic budget")
        tree2 = set(self.mod.git_list_tree(repo2, rev2))
        with self.assertRaises(self.mod.AuditError) as ctx2:
            self.mod.load_canonical_preamble_and_budget(repo2, rev2, tree2)
        self.assertEqual(ctx2.exception.code, "budget_source_missing")

    # spec: specs/ap/rsi.md#R4
    def test_slice_budget_exceeded_refuses(self) -> None:
        repo, _ = _init_scratch_repo(self.t)
        # Shrink MAX_AGY_PROMPT_BYTES below headroom so budget check fails closed.
        tiny_adhoc = ADHOC_WRAPPER.read_text(encoding="utf-8").replace(
            "MAX_AGY_PROMPT_BYTES = 120 * 1024", "MAX_AGY_PROMPT_BYTES = 1024"
        )
        _commit_file(repo, "scripts/ap-adhoc-run", tiny_adhoc, "tiny budget")
        with self.assertRaises(self.mod.AuditError) as ctx:
            self.mod.run_seam_scan(
                repo=repo,
                axis="config-consumer",
                dry_run=True,
                runs_dir=None,
                max_findings=3,
                min_confidence=0.80,
                ont_bin=str(self.t / "missing-ont"),
            )
        self.assertEqual(ctx.exception.code, "slice_budget_exceeded")


if __name__ == "__main__":
    unittest.main()
