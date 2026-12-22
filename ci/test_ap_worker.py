#!/usr/bin/env python3
"""Tests for scripts/ap-worker using fake herdr, ag-a, and ap commands on PATH."""

import json
import os
import stat
import subprocess
import sys
import tempfile
import textwrap
import time
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "scripts" / "ap-worker"

FAKE_HERDR = textwrap.dedent(
    """\
    #!/usr/bin/env python3
    import json, os, subprocess, sys
    from pathlib import Path

    state_file = Path(os.environ["FAKE_HERDR_STATE"])
    log_file = Path(os.environ["FAKE_HERDR_LOG"])
    args = sys.argv[1:]
    with log_file.open("a", encoding="utf-8") as fh:
        fh.write(json.dumps(args) + "\\n")

    if os.environ.get("FAKE_HERDR_FAIL_LIST") == "1" and args[:2] == ["pane", "list"]:
        sys.stderr.write("herdr unavailable\\n")
        sys.exit(1)

    state = json.loads(state_file.read_text(encoding="utf-8"))
    if args[:2] == ["pane", "list"]:
        if state.get("remove_after_list"):
            n = state.get("list_calls", 0) + 1
            state["list_calls"] = n
            if n >= state["remove_after_list"]:
                panes = [p for p in state["panes"] if p["pane_id"] not in state.get("remove_panes", [])]
                state["panes"] = panes
            state_file.write_text(json.dumps(state), encoding="utf-8")
        print(json.dumps({"id": "cli:pane:list", "result": {"panes": state["panes"]}}))
    elif args[:2] == ["tab", "create"]:
        assert "--no-focus" in args, f"missing --no-focus in {args}"
        idx = state.get("next_id", 10)
        state["next_id"] = idx + 1
        pid = f"w1:p{idx}"
        state["panes"].append({"pane_id": pid, "agent_status": "working"})
        state_file.write_text(json.dumps(state), encoding="utf-8")
        print(json.dumps({"result": {"root_pane": {"pane_id": pid}}}))
    elif args[:2] == ["pane", "run"]:
        pid, cmd = args[2], " ".join(args[3:])
        if os.environ.get("FAKE_HERDR_EXEC_CMD") == "1":
            env = dict(os.environ)
            proc = subprocess.run(["sh", "-c", cmd], env=env, capture_output=True, text=True)
            if proc.returncode != 0:
                sys.stderr.write(proc.stderr)
                sys.exit(proc.returncode)
        if os.environ.get("FAKE_HERDR_FAIL_RUN") == "1":
            sys.stderr.write("pane run failed\\n")
            sys.exit(1)
    elif args[:2] == ["pane", "read"]:
        print(state.get("pane_text", "ready"))
    elif args[:2] == ["pane", "send-keys"]:
        pass
    else:
        sys.stderr.write(f"unexpected fake herdr args: {args}\\n")
        sys.exit(2)
    """
)

FAKE_AG_A = textwrap.dedent(
    """\
    #!/usr/bin/env python3
    import json, os, sys
    from pathlib import Path
    out = Path(os.environ["FAKE_AG_A_OUT"])
    out.write_text(
        json.dumps({"argv": sys.argv[1:], "skip": os.environ.get("AP_REQUEST_SKIP")}),
        encoding="utf-8",
    )
    """
)

FAKE_AP = textwrap.dedent(
    """\
    #!/usr/bin/env python3
    import json, os, sys
    if sys.argv[1:] != ["status", "--quota"]:
        sys.exit(2)
    if os.environ.get("FAKE_AP_FAIL") == "1":
        sys.exit(1)
    print(json.dumps({
        "accounts": [
            {
                "account": "/root/.agy-accounts/a",
                "runtime": "agy",
                "status": "live",
                "windows": [
                    {"pool": "Gemini Models", "window": "weekly", "remaining_percent": 41.2, "disabled": False},
                    {"pool": "Gemini Models", "window": "5h", "remaining_percent": 92.5, "disabled": False},
                ],
            },
            {
                "account": "/root/.agy-accounts/b",
                "runtime": "agy",
                "status": "live",
                "windows": [
                    {"pool": "Claude and GPT models", "window": "weekly", "remaining_percent": 0.0, "disabled": False},
                    {"pool": "Claude and GPT models", "window": "5h", "remaining_percent": None, "disabled": True},
                ],
            },
        ]
    }))
    """
)


class ApWorkerTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.bin_dir = self.root / "bin"
        self.bin_dir.mkdir()
        self.state_dir = self.root / "workers"
        self.work_root = self.root / "work"
        self.work_root.mkdir()
        self.other_dir = self.root / "work2"
        self.other_dir.mkdir()
        self.policy = self.root / "policy.json"
        self.policy.write_text(
            json.dumps(
                {
                    "models": {
                        "allowed": ["gemini-helium-high", "gemini-4-neon-high", "gemini-4-neon-xhigh"],
                        "never": ["*-xhigh", "*-contributor"],
                    }
                }
            ),
            encoding="utf-8",
        )
        self.herdr_state = self.root / "herdr-state.json"
        self.herdr_log = self.root / "herdr.log"
        self.ag_out = self.root / "ag-out.json"
        self.herdr_state.write_text(
            json.dumps({"panes": [{"pane_id": "w0:existing", "agent_status": "working"}], "next_id": 10}),
            encoding="utf-8",
        )
        for name, body in (("herdr", FAKE_HERDR), ("ag-a", FAKE_AG_A), ("ap", FAKE_AP)):
            path = self.bin_dir / name
            path.write_text(body, encoding="utf-8")
            path.chmod(path.stat().st_mode | stat.S_IXUSR)

    def tearDown(self):
        self.tmp.cleanup()

    def env(self, **extra):
        base = {
            "PATH": f"{self.bin_dir}:{os.environ.get('PATH', '')}",
            "HERDR_ENV": "1",
            "HERDR_WORKSPACE_ID": "w1",
            "AP_WORKER_POLICY": str(self.policy),
            "AP_WORKER_DIR": str(self.state_dir),
            "AP_WORKER_WORK_ROOT": str(self.work_root),
            "AP_WORKER_POLL": "0.02",
            "FAKE_HERDR_STATE": str(self.herdr_state),
            "FAKE_HERDR_LOG": str(self.herdr_log),
            "FAKE_AG_A_OUT": str(self.ag_out),
        }
        base.update(extra)
        return base

    def run_cmd(self, *args, env=None):
        return subprocess.run(
            [sys.executable, str(SCRIPT), *args],
            env=self.env() if env is None else env,
            capture_output=True,
            text=True,
            timeout=15,
        )

    def herdr_calls(self):
        if not self.herdr_log.exists():
            return []
        return [json.loads(line) for line in self.herdr_log.read_text(encoding="utf-8").splitlines() if line]

    # spec: specs/ap/worker.md#R1
    def test_start_requires_herdr_env(self):
        brief = self.root / "brief.md"
        brief.write_text("hello", encoding="utf-8")
        result = self.root / "result.md"
        env = self.env()
        env.pop("HERDR_ENV", None)
        proc = self.run_cmd(
            "start", "--key", "k1", "--model", "gemini-helium-high",
            "--brief", str(brief), "--result", str(result), env=env,
        )
        self.assertEqual(proc.returncode, 2, proc.stderr)
        self.assertEqual(self.herdr_calls(), [])
        list_proc = self.run_cmd("list", env=env)
        self.assertEqual(list_proc.returncode, 0, list_proc.stderr)

    # spec: specs/ap/worker.md#R2
    def test_start_refuses_disallowed_model(self):
        brief = self.root / "brief.md"
        brief.write_text("hello", encoding="utf-8")
        for bad in ("unknown-model", "gemini-4-neon-xhigh", "gemini-contributor", "bad;model"):
            proc = self.run_cmd(
                "start", "--key", "k1", "--model", bad,
                "--brief", str(brief), "--result", str(self.root / f"res-{bad}.md"),
            )
            self.assertEqual(proc.returncode, 2, f"{bad}: {proc.stdout} {proc.stderr}")
        self.assertEqual(self.herdr_calls(), [])

    # spec: specs/ap/worker.md#R3
    def test_start_refuses_bad_key_missing_brief_and_existing_result(self):
        brief = self.root / "brief.md"
        brief.write_text("hello", encoding="utf-8")
        existing = self.root / "exists.md"
        existing.write_text("done", encoding="utf-8")
        cases = [
            ("../escape", brief, self.root / "r1.md"),
            ("a/b", brief, self.root / "r2.md"),
            ("k1", self.root / "missing.md", self.root / "r3.md"),
            ("k2", brief, existing),
        ]
        for key, bpath, rpath in cases:
            proc = self.run_cmd(
                "start", "--key", key, "--model", "gemini-helium-high",
                "--brief", str(bpath), "--result", str(rpath),
            )
            self.assertEqual(proc.returncode, 2, f"{key}: {proc.stderr}")
        self.assertEqual(self.herdr_calls(), [])

    # spec: specs/ap/worker.md#R4
    def test_start_refuses_running_key_and_allows_gone_pane(self):
        brief = self.root / "brief.md"
        brief.write_text("hello", encoding="utf-8")
        self.state_dir.mkdir(parents=True)
        (self.state_dir / "k1.json").write_text(
            json.dumps({
                "key": "k1", "model": "gemini-helium-high", "pane": "w0:existing",
                "brief": str(brief), "result": str(self.root / "old.md"),
                "cwd": str(self.work_root), "started_at": "2026-12-22T00:00:00Z",
            }),
            encoding="utf-8",
        )
        proc = self.run_cmd(
            "start", "--key", "k1", "--model", "gemini-helium-high",
            "--brief", str(brief), "--result", str(self.root / "new1.md"),
        )
        self.assertEqual(proc.returncode, 2, proc.stderr)
        fail_proc = self.run_cmd(
            "start", "--key", "k1", "--model", "gemini-helium-high",
            "--brief", str(brief), "--result", str(self.root / "new2.md"),
            env=self.env(FAKE_HERDR_FAIL_LIST="1"),
        )
        self.assertEqual(fail_proc.returncode, 2, fail_proc.stderr)
        self.herdr_state.write_text(json.dumps({"panes": [], "next_id": 20}), encoding="utf-8")
        ok_proc = self.run_cmd(
            "start", "--key", "k1", "--model", "gemini-helium-high",
            "--brief", str(brief), "--result", str(self.root / "new3.md"),
            "--cwd", str(self.work_root),
        )
        self.assertEqual(ok_proc.returncode, 0, ok_proc.stderr)
        rec = json.loads((self.state_dir / "k1.json").read_text(encoding="utf-8"))
        self.assertEqual(rec["pane"], "w1:p20")

    # spec: specs/ap/worker.md#R5
    # spec: specs/ap/worker.md#R9
    def test_start_passes_brief_without_quoting_faults_and_records_state(self):
        sentinel = self.root / "should-not-exist"
        bdir = self.root / "dir with 'quote' $HOME"
        bdir.mkdir()
        brief = bdir / "task brief.md"
        text = (
            "Line 1 with 'single' and \"double\" quotes.\n"
            f"Backticks `touch {sentinel}` and dollar $HOME and $(echo pwned)."
        )
        brief.write_text(text, encoding="utf-8")
        result = self.root / "result.md"
        cwd = self.work_root / "task-a"
        cwd.mkdir()
        proc = self.run_cmd(
            "start", "--key", "job-1", "--model", "gemini-helium-high",
            "--brief", str(brief), "--result", str(result), "--cwd", str(cwd),
            env=self.env(FAKE_HERDR_EXEC_CMD="1"),
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertFalse(sentinel.exists(), "command substitution ran inside brief")
        ag_data = json.loads(self.ag_out.read_text(encoding="utf-8"))
        self.assertEqual(ag_data["skip"], "1")
        self.assertEqual(ag_data["argv"], ["--model", "gemini-helium-high", "-i", text])
        rec = json.loads((self.state_dir / "job-1.json").read_text(encoding="utf-8"))
        self.assertEqual(rec["key"], "job-1")
        self.assertEqual(rec["model"], "gemini-helium-high")
        self.assertEqual(rec["pane"], "w1:p10")
        self.assertEqual(rec["brief"], str(brief.resolve()))
        self.assertEqual(rec["result"], str(result.resolve()))
        self.assertEqual(rec["cwd"], str(cwd.resolve()))
        self.assertIn("started_at", rec)
        self.assertNotIn("Backticks", proc.stdout + proc.stderr)
        for call in self.herdr_calls():
            self.assertNotEqual(call[:2], ["pane", "close"])
            if call[:2] in (["pane", "run"], ["pane", "read"], ["pane", "send-keys"]):
                self.assertEqual(call[2], "w1:p10")

    # spec: specs/ap/worker.md#R6
    def test_start_trust_prompt_only_under_work_root_and_when_shown(self):
        brief = self.root / "brief.md"
        brief.write_text("brief text", encoding="utf-8")
        # 1. Under work root and trust prompt shown -> Enter is sent.
        self.herdr_state.write_text(
            json.dumps({"panes": [], "next_id": 1, "pane_text": "Do you trust this folder? Enter to continue"}),
            encoding="utf-8",
        )
        sub = self.work_root / "w1"
        sub.mkdir()
        proc = self.run_cmd(
            "start", "--key", "t1", "--model", "gemini-helium-high",
            "--brief", str(brief), "--result", str(self.root / "tr1.md"), "--cwd", str(sub),
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        keys = [c for c in self.herdr_calls() if c[:2] == ["pane", "send-keys"]]
        self.assertEqual(keys, [["pane", "send-keys", "w1:p1", "Enter"]])

        # 2. Under work root but pane already running ("esc to cancel") -> no Enter.
        self.herdr_log.unlink()
        self.herdr_state.write_text(
            json.dumps({"panes": [], "next_id": 2, "pane_text": "Thinking... esc to cancel"}),
            encoding="utf-8",
        )
        proc = self.run_cmd(
            "start", "--key", "t2", "--model", "gemini-helium-high",
            "--brief", str(brief), "--result", str(self.root / "tr2.md"), "--cwd", str(sub),
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual([c for c in self.herdr_calls() if c[:2] == ["pane", "send-keys"]], [])

        # 3. Outside work root (sibling prefix work2) even with trust prompt -> no read, no Enter.
        self.herdr_log.unlink()
        self.herdr_state.write_text(
            json.dumps({"panes": [], "next_id": 3, "pane_text": "Do you trust this folder?"}),
            encoding="utf-8",
        )
        proc = self.run_cmd(
            "start", "--key", "t3", "--model", "gemini-helium-high",
            "--brief", str(brief), "--result", str(self.root / "tr3.md"), "--cwd", str(self.other_dir),
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual([c for c in self.herdr_calls() if c[:2] in (["pane", "read"], ["pane", "send-keys"])], [])

    # spec: specs/ap/worker.md#R7
    def test_wait_ignores_idle_handles_done_gone_and_timeout(self):
        self.state_dir.mkdir(parents=True)
        r1 = self.root / "r1.md"
        r2 = self.root / "r2.md"
        for key, pane, res in (("a", "w1:p1", r1), ("b", "w1:p2", r2)):
            (self.state_dir / f"{key}.json").write_text(
                json.dumps({
                    "key": key, "model": "gemini-helium-high", "pane": pane,
                    "brief": str(self.root / "b.md"), "result": str(res),
                    "cwd": str(self.work_root), "started_at": "2026-12-22T00:00:00Z",
                }),
                encoding="utf-8",
            )
        # Panes are idle/done with no result file -> wait must time out, not finish early.
        self.herdr_state.write_text(
            json.dumps({
                "panes": [
                    {"pane_id": "w1:p1", "agent_status": "idle"},
                    {"pane_id": "w1:p2", "agent_status": "done"},
                ]
            }),
            encoding="utf-8",
        )
        t0 = time.monotonic()
        tproc = self.run_cmd("wait", "--keys", "a,b", "--timeout", "0.25")
        self.assertGreaterEqual(time.monotonic() - t0, 0.2)
        self.assertEqual(tproc.returncode, 1)
        self.assertIn("a: TIMEOUT", tproc.stdout)
        self.assertIn("b: TIMEOUT", tproc.stdout)
        for call in self.herdr_calls():
            self.assertEqual(call[:2], ["pane", "list"])

        # One finished, one pane gone -> returns exit 1 with first line and GONE.
        r1.write_text("STATUS: green\ndetails here\n", encoding="utf-8")
        self.herdr_state.write_text(
            json.dumps({
                "panes": [
                    {"pane_id": "w1:p1", "agent_status": "idle"},
                    {"pane_id": "w1:p2", "agent_status": "working"},
                ],
                "remove_after_list": 2,
                "remove_panes": ["w1:p2"],
            }),
            encoding="utf-8",
        )
        gproc = self.run_cmd("wait", "--keys", "a,b", "--timeout", "5")
        self.assertEqual(gproc.returncode, 1)
        self.assertEqual(gproc.stdout.splitlines(), ["a: STATUS: green", "b: GONE (pane w1:p2)"])

        # Both finished -> returns exit 0 with first lines.
        r2.write_text("STATUS: red\nwhy\n", encoding="utf-8")
        oproc = self.run_cmd("wait", "--keys", "a,b", "--timeout", "5")
        self.assertEqual(oproc.returncode, 0, oproc.stderr)
        self.assertEqual(oproc.stdout.splitlines(), ["a: STATUS: green", "b: STATUS: red"])

    # spec: specs/ap/worker.md#R8
    def test_list_prints_workers_and_quota(self):
        empty_proc = self.run_cmd("list")
        self.assertEqual(empty_proc.returncode, 0, empty_proc.stderr)
        self.assertIn("/root/.agy-accounts/a", empty_proc.stdout)
        self.assertIn("disabled", empty_proc.stdout)

        self.state_dir.mkdir(parents=True)
        res = self.root / "r1.md"
        res.write_text("STATUS: green\n", encoding="utf-8")
        (self.state_dir / "w1.json").write_text(
            json.dumps({
                "key": "w1", "model": "gemini-helium-high", "pane": "w1:p1",
                "brief": str(self.root / "b.md"), "result": str(res),
                "cwd": str(self.work_root), "started_at": "2026-12-22T00:00:00Z",
            }),
            encoding="utf-8",
        )
        (self.state_dir / "w2.json").write_text(
            json.dumps({
                "key": "w2", "model": "gemini-4-neon-high", "pane": "w1:p2",
                "brief": str(self.root / "b.md"), "result": str(self.root / "missing.md"),
                "cwd": str(self.work_root), "started_at": "2026-12-22T00:00:00Z",
            }),
            encoding="utf-8",
        )
        proc = self.run_cmd("list")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        lines = proc.stdout.splitlines()
        self.assertEqual(len(lines), 4, lines)
        self.assertIn("w1", lines[0])
        self.assertIn("gemini-helium-high", lines[0])
        self.assertIn("result=yes", lines[0])
        self.assertIn("w2", lines[1])
        self.assertIn("result=no", lines[1])
        self.assertIn("Gemini Models/weekly=41%", lines[2])
        self.assertIn("/root/.agy-accounts/b", lines[3])

        fail_proc = self.run_cmd("list", env=self.env(FAKE_AP_FAIL="1"))
        self.assertEqual(fail_proc.returncode, 0, fail_proc.stderr)
        self.assertIn("quota unavailable", fail_proc.stdout)

    # spec: specs/ap/worker.md#R9
    def test_start_failure_never_prints_brief_or_credential(self):
        secret_brief = "TOP_SECRET_BRIEF_MARKER_12345"
        secret_tok = "ghp_TOP_SECRET_TOKEN_MARKER_67890"
        brief = self.root / "brief.md"
        brief.write_text(secret_brief, encoding="utf-8")
        proc = self.run_cmd(
            "start", "--key", "s1", "--model", "gemini-helium-high",
            "--brief", str(brief), "--result", str(self.root / "sr.md"),
            env=self.env(FAKE_HERDR_FAIL_RUN="1", GH_TOKEN=secret_tok),
        )
        self.assertNotEqual(proc.returncode, 0)
        combined = proc.stdout + proc.stderr
        self.assertNotIn(secret_brief, combined)
        self.assertNotIn(secret_tok, combined)

    # spec: specs/ap/worker.md#R10
    def test_script_exists_is_executable_and_at_most_150_lines(self):
        self.assertTrue(SCRIPT.is_file())
        self.assertTrue(os.access(SCRIPT, os.X_OK))
        lines = SCRIPT.read_text(encoding="utf-8").splitlines()
        self.assertLessEqual(len(lines), 150, f"expected <= 150 lines, got {len(lines)}")


if __name__ == "__main__":
    unittest.main()
