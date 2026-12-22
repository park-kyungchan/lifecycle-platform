#!/usr/bin/env python3
"""Tests for ap-worker, ap-worker-start, ap-worker-clean, ap-worker-advance, and Acceptance planted faults."""

import datetime as dt
import fcntl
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
START_SCRIPT = REPO / "scripts" / "ap-worker-start"
CLEAN_SCRIPT = REPO / "scripts" / "ap-worker-clean"
ADVANCE_SCRIPT = REPO / "scripts" / "ap-worker-advance"
SERVICE = REPO / "deploy" / "ap-worker-advance.service"
TIMER = REPO / "deploy" / "ap-worker-advance.timer"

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

    if os.environ.get("FAKE_HERDR_FAIL_LIST") == "1" and args[:2] in (["pane", "list"], ["agent", "list"]):
        sys.stderr.write("herdr unavailable\\n")
        sys.exit(1)

    state = json.loads(state_file.read_text(encoding="utf-8"))
    if args[:2] == ["pane", "list"]:
        if state.get("remove_after_list"):
            n = state.get("list_calls", 0) + 1
            state["list_calls"] = n
            if n >= state["remove_after_list"]:
                state["panes"] = [p for p in state["panes"] if p["pane_id"] not in state.get("remove_panes", [])]
            state_file.write_text(json.dumps(state), encoding="utf-8")
        print(json.dumps({"id": "cli:pane:list", "result": {"panes": state["panes"]}}))
    elif args[:2] == ["agent", "list"]:
        agents = state["agents"] if "agents" in state else [
            p for p in state["panes"] if p.get("agent_status") is not None or p.get("agent")
        ]
        print(json.dumps({"id": "cli:agent:list", "result": {"agents": agents}}))
    elif args[:2] == ["pane", "process-info"]:
        pane = args[args.index("--pane") + 1] if "--pane" in args else ""
        pinfo = (state.get("procs") or {}).get(pane, {"shell_pid": 100, "foreground_processes": []})
        print(json.dumps({"result": {"process_info": {"pane_id": pane, **pinfo}}}))
    elif args[:2] == ["pane", "close"]:
        pid = args[2]
        state["panes"] = [p for p in state["panes"] if p["pane_id"] != pid]
        if "agents" in state:
            state["agents"] = [a for a in state["agents"] if a["pane_id"] != pid]
        state_file.write_text(json.dumps(state), encoding="utf-8")
    elif args[:2] == ["tab", "create"]:
        assert "--no-focus" in args, f"missing --no-focus in {args}"
        idx = state.get("next_id", 10)
        state["next_id"] = idx + 1
        pid = f"w1:p{idx}"
        entry = {"pane_id": pid, "agent": "agy", "agent_status": "working"}
        state["panes"].append(entry)
        if "agents" in state:
            state["agents"].append(entry)
        state_file.write_text(json.dumps(state), encoding="utf-8")
        print(json.dumps({"result": {"root_pane": {"pane_id": pid}}}))
    elif args[:2] == ["pane", "run"]:
        pid, cmd = args[2], " ".join(args[3:])
        if os.environ.get("FAKE_HERDR_EXEC_CMD") == "1":
            proc = subprocess.run(["sh", "-c", cmd], env=dict(os.environ), capture_output=True, text=True)
            if proc.returncode != 0:
                sys.stderr.write(proc.stderr)
                sys.exit(proc.returncode)
        if os.environ.get("FAKE_HERDR_FAIL_RUN") == "1":
            sys.stderr.write("pane run failed\\n")
            sys.exit(1)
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
        json.dumps({
            "argv": sys.argv[1:],
            "skip": os.environ.get("AP_REQUEST_SKIP"),
            "gh_token": os.environ.get("GH_TOKEN"),
        }),
        encoding="utf-8",
    )
    """
)

FAKE_AP = textwrap.dedent(
    """\
    #!/usr/bin/env python3
    import json, os, sys
    from pathlib import Path

    log_path = os.environ.get("FAKE_AP_LOG")
    stdin_text = "" if sys.argv[1:3] == ["status", "--quota"] else sys.stdin.read()
    if log_path:
        with Path(log_path).open("a", encoding="utf-8") as fh:
            fh.write(json.dumps({"argv": sys.argv[1:], "stdin": stdin_text, "ont_role": os.environ.get("ONT_ROLE")}) + "\\n")

    if sys.argv[1:] == ["status", "--quota"]:
        if os.environ.get("FAKE_AP_FAIL") == "1":
            sys.exit(1)
        qfile = os.environ.get("FAKE_QUOTA_FILE")
        if qfile and Path(qfile).exists():
            print(Path(qfile).read_text(encoding="utf-8"))
        else:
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
                        "account": "/root/.codex-template",
                        "runtime": "codex",
                        "status": "live",
                        "windows": [{"window": "weekly", "remaining_percent": 60.0, "disabled": False}],
                    },
                ]
            }))
        sys.exit(0)

    if len(sys.argv) >= 3 and sys.argv[1] == "merge" and sys.argv[2] in ("request", "approve"):
        rc = int(os.environ.get("FAKE_AP_MERGE_RC", "0"))
        if rc != 0:
            sys.stderr.write(json.dumps({"error": {"code": os.environ.get("FAKE_AP_MERGE_ERR", "held"), "field": "merge", "detail": ""}}) + "\\n")
            sys.exit(rc)
        print(json.dumps({"merge": "m-new-1", "status": "queued", "position": 1, "worker": "started"}))
        sys.exit(0)
    sys.exit(2)
    """
)

FAKE_GH = textwrap.dedent(
    """\
    #!/usr/bin/env python3
    import json, os, sys
    from pathlib import Path

    log_path = os.environ.get("FAKE_GH_LOG")
    if log_path:
        with Path(log_path).open("a", encoding="utf-8") as fh:
            fh.write(json.dumps({"argv": sys.argv[1:], "home": os.environ.get("HOME")}) + "\\n")
    if os.environ.get("FAKE_GH_FAIL") == "1":
        sys.stderr.write("gh unreachable\\n")
        sys.exit(1)
    args = sys.argv[1:]
    if args[:2] == ["pr", "view"]:
        pr = str(args[2])
        data = json.loads(Path(os.environ["FAKE_GH_STATE"]).read_text(encoding="utf-8"))
        if pr not in data:
            sys.exit(1)
        print(json.dumps(data[pr]))
        sys.exit(0)
    if args[:2] == ["pr", "create"]:
        print("https://github.com/park-kyungchan/lifecycle-platform/pull/991")
        sys.exit(0)
    if args[:2] == ["pr", "ready"]:
        sys.exit(0)
    sys.exit(2)
    """
)

FAKE_ONT = textwrap.dedent(
    """\
    #!/usr/bin/env python3
    import json, os, sys
    from pathlib import Path

    body = sys.stdin.read()
    log_path = os.environ.get("FAKE_ONT_LOG")
    if log_path:
        with Path(log_path).open("a", encoding="utf-8") as fh:
            fh.write(json.dumps({"argv": sys.argv[1:], "body": body, "ont_role": os.environ.get("ONT_ROLE")}) + "\\n")
    if os.environ.get("FAKE_ONT_FAIL") == "1":
        sys.stderr.write("store down\\n")
        sys.exit(1)
    req = json.loads(body or "{}")
    args = sys.argv[1:]
    if args == ["search"]:
        state = json.loads(Path(os.environ["FAKE_ONT_STATE"]).read_text(encoding="utf-8"))
        objs = state.get(req.get("object_type"), [])
        where = req.get("where") or {}
        def matches(obj, clause):
            if not clause: return True
            if "all" in clause: return all(matches(obj, c) for c in clause["all"])
            if "eq" in clause:
                k, v = clause["eq"]
                return obj["head"]["fields"].get(k, {}).get("value") == v
            return True
        print(json.dumps({"status": "ok", "result": {"objects": [o for o in objs if matches(o, where)]}}))
        sys.exit(0)
    if args == ["action", "apply"]:
        print(json.dumps({"status": "ok", "result": {"outcome": "applied"}}))
        sys.exit(0)
    sys.exit(2)
    """
)

FAKE_GIT = textwrap.dedent(
    """\
    #!/usr/bin/env python3
    import json, os, shutil, sys
    from pathlib import Path

    log_path = os.environ.get("FAKE_GIT_LOG")
    if log_path:
        with Path(log_path).open("a", encoding="utf-8") as fh:
            fh.write(json.dumps({"argv": sys.argv[1:], "home": os.environ.get("HOME")}) + "\\n")
    args = sys.argv[1:]
    cwd = args[args.index("-C") + 1] if "-C" in args else "."
    if "status" in args and "--porcelain" in args:
        dirty = Path(cwd) / ".fake-dirty"
        if dirty.exists() or os.environ.get("FAKE_GIT_DIRTY") == "1":
            print("?? unsaved.txt")
        sys.exit(0)
    if "rev-parse" in args and "HEAD" in args:
        print(os.environ.get("FAKE_GIT_HEAD", "a" * 40))
        sys.exit(0)
    if "push" in args:
        sys.exit(int(os.environ.get("FAKE_GIT_PUSH_RC", "0")))
    if "fetch" in args:
        sys.exit(int(os.environ.get("FAKE_GIT_FETCH_RC", "0")))
    if "merge-tree" in args:
        sys.exit(int(os.environ.get("FAKE_GIT_MERGE_RC", "0")))
    if "worktree" in args and "remove" in args:
        wt = Path(args[args.index("remove") + 1])
        if wt.exists():
            shutil.rmtree(wt)
        sys.exit(0)
    if "branch" in args:
        sys.exit(0)
    sys.exit(0)
    """
)

FAKE_REVIEW = textwrap.dedent(
    """\
    #!/usr/bin/env python3
    import json, os, sys
    from pathlib import Path
    with Path(os.environ["FAKE_REVIEW_LOG"]).open("a", encoding="utf-8") as fh:
        fh.write(json.dumps(sys.argv[1:]) + "\\n")
    """
)


def ont_obj(otype, key, fields, observed_at=1797600000):
    return {
        "id": {"object_type": otype, "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": key},
        "head": {"observed_at": observed_at, "fields": {k: {"kind": "value", "value": v} for k, v in fields.items()}},
    }


def iso_ago(seconds):
    return (dt.datetime.now(dt.timezone.utc) - dt.timedelta(seconds=seconds)).strftime("%Y-%m-%dT%H:%M:%SZ")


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
        self.clone_dir = self.root / "clone"
        self.clone_dir.mkdir()
        self.cli_settings = self.root / "cli-settings.json"
        self.cli_settings.write_text(json.dumps({"colorScheme": "dark", "trustedWorkspaces": []}), encoding="utf-8")
        self.policy = self.root / "policy.json"
        self.policy.write_text(
            json.dumps({
                "models": {
                    "allowed": ["gemini-helium-high", "gemini-4-neon-high", "gemini-4-neon-xhigh", "opus", "gpt-6.2-sol"],
                    "never": ["*-xhigh", "*-contributor"],
                },
                "repositories": {"park-kyungchan/lifecycle-platform": {"clone": str(self.clone_dir)}},
                "quota_routing": {
                    "min_remaining_percent": 5,
                    "tiers": {
                        "review_large": [
                            {"runtime": "claude", "model": "opus", "effort": "high"},
                            {"runtime": "codex", "model": "gpt-6.2-sol", "effort": "high"},
                            {"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"},
                        ]
                    },
                },
            }),
            encoding="utf-8",
        )
        self.herdr_state = self.root / "herdr-state.json"
        self.herdr_log = self.root / "herdr.log"
        self.ag_out = self.root / "ag-out.json"
        self.ap_log = self.root / "ap.log"
        self.quota_file = self.root / "quota.json"
        self.gh_state = self.root / "gh-state.json"
        self.gh_log = self.root / "gh.log"
        self.ont_state = self.root / "ont-state.json"
        self.ont_log = self.root / "ont.log"
        self.git_log = self.root / "git.log"
        self.review_log = self.root / "review.log"
        self.herdr_state.write_text(
            json.dumps({"panes": [{"pane_id": "w0:existing", "agent": "agy", "agent_status": "working"}], "next_id": 10}),
            encoding="utf-8",
        )
        self.gh_state.write_text(json.dumps({}), encoding="utf-8")
        self.ont_state.write_text(json.dumps({"review": [], "merge": []}), encoding="utf-8")
        for name, body in (
            ("herdr", FAKE_HERDR), ("ag-a", FAKE_AG_A), ("ap", FAKE_AP),
            ("gh", FAKE_GH), ("ont", FAKE_ONT), ("git", FAKE_GIT), ("ap-review", FAKE_REVIEW),
        ):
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
            "AP_WORKER_CLI_SETTINGS": str(self.cli_settings),
            "AP_WORKER_POLL": "0.02",
            "AP_WORKER_GRACE": "0",
            "AP_WORKER_ESCALATE": "600",
            "AP_WORKER_REVIEW_CMD": "ap-review",
            "AP_WORKER_HOST_HOME": "/root",
            "FAKE_HERDR_STATE": str(self.herdr_state),
            "FAKE_HERDR_LOG": str(self.herdr_log),
            "FAKE_AG_A_OUT": str(self.ag_out),
            "FAKE_AP_LOG": str(self.ap_log),
            "FAKE_GH_STATE": str(self.gh_state),
            "FAKE_GH_LOG": str(self.gh_log),
            "FAKE_ONT_STATE": str(self.ont_state),
            "FAKE_ONT_LOG": str(self.ont_log),
            "FAKE_GIT_LOG": str(self.git_log),
            "FAKE_REVIEW_LOG": str(self.review_log),
        }
        if self.quota_file.exists():
            base["FAKE_QUOTA_FILE"] = str(self.quota_file)
        base.update(extra)
        return base

    def run_cmd(self, *args, env=None):
        return subprocess.run(
            [sys.executable, str(SCRIPT), *args],
            env=self.env() if env is None else env,
            capture_output=True, text=True, timeout=15,
        )

    def read_jsonl(self, path):
        if not path.exists():
            return []
        return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line]

    def write_item(self, key, **fields):
        self.state_dir.mkdir(parents=True, exist_ok=True)
        brief = self.root / f"{key}.brief.md"
        if not brief.exists():
            brief.write_text(f"brief for {key}", encoding="utf-8")
        res = Path(fields.pop("result", self.root / f"{key}.result.md"))
        wt = Path(fields.pop("cwd", self.work_root / f"wt-{key}"))
        wt.mkdir(parents=True, exist_ok=True)
        rec = {
            "key": key, "model": "gemini-4-neon-high", "pane": f"w1:p-{key}",
            "brief": str(brief), "result": str(res), "cwd": str(wt), "worktree": str(wt),
            "started_at": iso_ago(300), "state_at": iso_ago(300), "step_started_at": iso_ago(300),
            "state": "running", "repository": "park-kyungchan/lifecycle-platform",
            "author_family": "google", "rounds": 0, "attempts": 1,
        }
        rec.update(fields)
        (self.state_dir / f"{key}.json").write_text(json.dumps(rec) + "\n", encoding="utf-8")
        return rec, res

    def load_item(self, key):
        return json.loads((self.state_dir / f"{key}.json").read_text(encoding="utf-8"))

    # spec: specs/ap/worker.md#R1
    def test_lead_killed_with_items_open_and_herdr_env_guard(self):
        # Direct start needs HERDR_ENV=1; advance/wait/list/stats/clean run without Lead session.
        brief = self.root / "b.md"
        brief.write_text("hi", encoding="utf-8")
        env = self.env()
        env.pop("HERDR_ENV", None)
        p = self.run_cmd("start", "--key", "k1", "--model", "gemini-helium-high",
                         "--brief", str(brief), "--result", str(self.root / "r.md"),
                         "--cwd", str(self.work_root), env=env)
        self.assertEqual(p.returncode, 2, p.stderr)
        self.assertEqual(self.read_jsonl(self.herdr_log), [])
        # Planted fault #4: Lead session killed (no HERDR_ENV) with open item in wanted -> advance starts it.
        self.write_item("w-leadless", state="wanted", pane="")
        self.herdr_state.write_text(json.dumps({"panes": [], "next_id": 5}), encoding="utf-8")
        adv = self.run_cmd("advance", env=env)
        self.assertEqual(adv.returncode, 0, adv.stderr)
        self.assertEqual(self.load_item("w-leadless")["state"], "running")

    # spec: specs/ap/worker.md#R2
    def test_start_refuses_disallowed_model_and_expired_login(self):
        brief = self.root / "brief.md"
        brief.write_text("hello", encoding="utf-8")
        for bad in ("unknown-model", "gemini-4-neon-xhigh", "gemini-contributor", "bad;model"):
            proc = self.run_cmd("start", "--key", "k1", "--model", bad,
                                "--brief", str(brief), "--result", str(self.root / f"r-{bad}.md"),
                                "--cwd", str(self.work_root))
            self.assertEqual(proc.returncode, 2)
        # Planted fault #1 (no login): agy account not live -> start refuses preflight.
        self.quota_file.write_text(json.dumps({
            "accounts": [{"account": "/root/.agy-accounts/a", "runtime": "agy", "status": "expired", "windows": []}]
        }), encoding="utf-8")
        p_login = self.run_cmd("start", "--key", "k-nologin", "--model", "gemini-helium-high",
                               "--brief", str(brief), "--result", str(self.root / "r-nl.md"),
                               "--cwd", str(self.work_root))
        self.assertEqual(p_login.returncode, 1)
        self.assertIn("login", p_login.stderr.lower())

    # spec: specs/ap/worker.md#R3
    def test_start_refuses_bad_key_missing_brief_and_existing_result(self):
        brief = self.root / "brief.md"
        brief.write_text("hello", encoding="utf-8")
        existing = self.root / "exists.md"
        existing.write_text("done", encoding="utf-8")
        for key, bp, rp in (("../escape", brief, self.root / "r1.md"), ("k1", self.root / "missing.md", self.root / "r2.md"), ("k2", brief, existing)):
            p = self.run_cmd("start", "--key", key, "--model", "gemini-helium-high", "--brief", str(bp), "--result", str(rp), "--cwd", str(self.work_root))
            self.assertEqual(p.returncode, 2)
        self.assertEqual(self.read_jsonl(self.herdr_log), [])

    # spec: specs/ap/worker.md#R4
    def test_start_refuses_running_key_and_allows_gone_pane(self):
        brief = self.root / "brief.md"
        brief.write_text("hello", encoding="utf-8")
        self.write_item("k1", pane="w0:existing", result=str(self.root / "old.md"))
        self.assertEqual(self.run_cmd("start", "--key", "k1", "--model", "gemini-helium-high",
                                      "--brief", str(brief), "--result", str(self.root / "n1.md"), "--cwd", str(self.work_root)).returncode, 2)
        self.herdr_state.write_text(json.dumps({"panes": [], "next_id": 20}), encoding="utf-8")
        ok = self.run_cmd("start", "--key", "k1", "--model", "gemini-helium-high",
                          "--brief", str(brief), "--result", str(self.root / "n2.md"), "--cwd", str(self.work_root))
        self.assertEqual(ok.returncode, 0, ok.stderr)
        self.assertEqual(self.load_item("k1")["pane"], "w1:p20")

    # spec: specs/ap/worker.md#R5
    # spec: specs/ap/worker.md#R9
    def test_start_pretrusts_settings_strips_github_token_and_quotes_safely(self):
        # Planted fault #1 (untrusted directory & no worker GitHub login):
        # 1. Untrusted directory outside work root is refused without calling herdr.
        brief = self.root / "task 'quote' $HOME.md"
        sentinel = self.root / "should-not-exist"
        text = f"Line with 'single' \"double\" `touch {sentinel}` $HOME $(echo no)."
        brief.write_text(text, encoding="utf-8")
        ref = self.run_cmd("start", "--key", "bad-dir", "--model", "gemini-helium-high",
                           "--brief", str(brief), "--result", str(self.root / "bad.md"), "--cwd", str(self.other_dir))
        self.assertEqual(ref.returncode, 2)
        self.assertEqual(self.read_jsonl(self.herdr_log), [])

        # 2. Untrusted directory inside work root is added to CLI settings beforehand; zero pane read/send-keys!
        cwd = self.work_root / "task-a"
        cwd.mkdir()
        proc = self.run_cmd("start", "--key", "job-1", "--model", "gemini-helium-high",
                            "--brief", str(brief), "--result", str(self.root / "res.md"), "--cwd", str(cwd),
                            "--branch", "lc/job-1", "--repo", "park-kyungchan/lifecycle-platform",
                            env=self.env(FAKE_HERDR_EXEC_CMD="1", GH_TOKEN="FAKE_WORKER_TOKEN_NEVER_LEAK"))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertFalse(sentinel.exists())
        settings = json.loads(self.cli_settings.read_text(encoding="utf-8"))
        self.assertIn(str(cwd.resolve()), settings["trustedWorkspaces"])
        self.assertEqual(settings["colorScheme"], "dark")
        ag_data = json.loads(self.ag_out.read_text(encoding="utf-8"))
        self.assertEqual(ag_data["skip"], "1")
        self.assertEqual(ag_data["argv"], ["--model", "gemini-helium-high", "-i", text])
        self.assertIsNone(ag_data["gh_token"])
        self.assertNotIn("FAKE_WORKER_TOKEN", proc.stdout + proc.stderr)
        for call in self.read_jsonl(self.herdr_log):
            self.assertNotIn(call[:2], (["pane", "read"], ["pane", "send-keys"], ["pane", "close"]))

    # spec: specs/ap/worker.md#R6
    # spec: specs/ap/worker.md#R9
    def test_clean_protects_unsaved_worktree_unregistered_pane_and_keep_flag(self):
        # Planted fault #7: unsaved file in finished worktree beside an unregistered pane w9:stranger.
        rec, res = self.write_item("w-dirty", pane="w1:p-dirty", branch="lc/dirty", state="cleaning")
        res.write_text("STATUS: green\n", encoding="utf-8")
        wt = Path(rec["worktree"])
        (wt / ".fake-dirty").write_text("dirty", encoding="utf-8")
        (wt / "unsaved.txt").write_text("important work", encoding="utf-8")
        self.herdr_state.write_text(json.dumps({
            "panes": [
                {"pane_id": "w1:p-dirty", "agent": "agy", "agent_status": "idle"},
                {"pane_id": "w9:stranger", "agent": "agy", "agent_status": "working"},
            ]
        }), encoding="utf-8")
        p_dirty = self.run_cmd("clean", "--key", "w-dirty")
        self.assertEqual(p_dirty.returncode, 1)
        self.assertTrue((wt / "unsaved.txt").exists(), "unsaved file must never be deleted")
        self.assertIn("unsaved files", self.load_item("w-dirty")["clean_blocked"])
        for call in self.read_jsonl(self.herdr_log):
            self.assertNotIn("w9:stranger", call)

        # Clean worktree with keep=True -> worktree removed, pane stays open, record reaches gone.
        (wt / ".fake-dirty").unlink()
        (wt / "unsaved.txt").unlink()
        rec2 = self.load_item("w-dirty")
        rec2["keep"] = True
        (self.state_dir / "w-dirty.json").write_text(json.dumps(rec2), encoding="utf-8")
        p_keep = self.run_cmd("clean", "--key", "w-dirty")
        self.assertEqual(p_keep.returncode, 0, p_keep.stderr)
        self.assertEqual(self.load_item("w-dirty")["state"], "gone")
        self.assertFalse(wt.exists())
        panes_now = [p["pane_id"] for p in json.loads(self.herdr_state.read_text(encoding="utf-8"))["panes"]]
        self.assertIn("w9:stranger", panes_now)

    # spec: specs/ap/worker.md#R7
    def test_wait_handles_done_with_running_process_dead_cli_first_finish_and_exception(self):
        _, r1 = self.write_item("a", pane="w1:p1")
        _, r2 = self.write_item("b", pane="w1:p2")
        # Planted fault #3: pane shows done while a foreground command still runs -> wait blocks to timeout!
        self.herdr_state.write_text(json.dumps({
            "panes": [{"pane_id": "w1:p1", "agent": "agy", "agent_status": "done"}, {"pane_id": "w1:p2"}],
            "agents": [{"pane_id": "w1:p1", "agent": "agy", "agent_status": "done"}],
            "procs": {"w1:p2": {"shell_pid": 100, "foreground_processes": [{"pid": 200, "name": "cargo"}]}},
        }), encoding="utf-8")
        tproc = self.run_cmd("wait", "--keys", "a,b", "--timeout", "0.15")
        self.assertEqual(tproc.returncode, 1)
        self.assertIn("a: TIMEOUT", tproc.stdout)
        self.assertIn("b: TIMEOUT", tproc.stdout)

        # Dead CLI with no running process wakes immediately.
        self.herdr_state.write_text(json.dumps({
            "panes": [{"pane_id": "w1:p1", "agent": "agy", "agent_status": "working"}, {"pane_id": "w1:p2"}],
            "agents": [{"pane_id": "w1:p1", "agent": "agy", "agent_status": "working"}],
            "procs": {"w1:p2": {"shell_pid": 100, "foreground_processes": []}},
        }), encoding="utf-8")
        dproc = self.run_cmd("wait", "--keys", "a,b", "--timeout", "5")
        self.assertEqual(dproc.returncode, 1)
        self.assertIn("b: DEAD_CLI (pane w1:p2)", dproc.stdout)

        # First finished item wakes immediately without waiting for the second.
        self.herdr_state.write_text(json.dumps({
            "panes": [{"pane_id": "w1:p1", "agent": "agy", "agent_status": "working"}, {"pane_id": "w1:p2", "agent": "agy", "agent_status": "working"}]
        }), encoding="utf-8")
        r1.write_text("STATUS: green\n", encoding="utf-8")
        fproc = self.run_cmd("wait", "--keys", "a,b", "--timeout", "5")
        self.assertEqual(fproc.returncode, 0, fproc.stdout + fproc.stderr)
        self.assertEqual(fproc.stdout.splitlines(), ["a: STATUS: green", "b: RUNNING (pane w1:p2)"])

        # Active exception wakes immediately with exit 1.
        r1.unlink()
        rb = self.load_item("b")
        rb["exception"] = {"reason": "repair limit", "at": iso_ago(10), "finding_opened": False}
        (self.state_dir / "b.json").write_text(json.dumps(rb), encoding="utf-8")
        eproc = self.run_cmd("wait", "--keys", "a,b", "--timeout", "5")
        self.assertEqual(eproc.returncode, 1)
        self.assertIn("b: EXCEPTION", eproc.stdout)

    # spec: specs/ap/worker.md#R8
    def test_list_prints_exceptions_first_then_workers_heartbeat_and_quota(self):
        _, r1 = self.write_item("w1", model="gemini-helium-high", state="running")
        r1.write_text("STATUS: green\n", encoding="utf-8")
        self.write_item("w2", state="exception", exception={"reason": "dirty overlap", "at": iso_ago(30), "finding_opened": False})
        (self.state_dir / "advance.heartbeat").write_text(json.dumps({"at": iso_ago(5), "epoch": int(time.time()) - 5}), encoding="utf-8")
        proc = self.run_cmd("list")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        lines = proc.stdout.splitlines()
        self.assertTrue(lines[0].startswith("exception w2 "), lines)
        self.assertTrue(lines[1].startswith("worker w1 state=running"), lines)
        self.assertTrue(any(l.startswith("heartbeat at=") for l in lines), lines)
        self.assertTrue(any("Gemini Models/weekly=41%" in l for l in lines), lines)

    # spec: specs/ap/worker.md#R10
    def test_all_four_scripts_executable_and_within_line_budgets(self):
        for path, cap in ((SCRIPT, 150), (START_SCRIPT, 150), (CLEAN_SCRIPT, 150), (ADVANCE_SCRIPT, 300)):
            self.assertTrue(path.is_file(), str(path))
            self.assertTrue(os.access(path, os.X_OK), str(path))
            n = len(path.read_text(encoding="utf-8").splitlines())
            self.assertLessEqual(n, cap, f"{path.name}: {n} > {cap}")

    # spec: specs/ap/worker.md#R11
    def test_advance_lock_cap_ready_restart_recovery_and_outages(self):
        # 1. Held lock prevents overlapping pass.
        self.state_dir.mkdir(parents=True, exist_ok=True)
        with (self.state_dir / "advance.lock").open("w", encoding="utf-8") as fh:
            fcntl.flock(fh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.assertEqual(self.run_cmd("advance").returncode, 0)
            self.assertEqual(self.read_jsonl(self.herdr_log), [])

        # 2. Planted fault #5: restart between act and record (state=ready with already-live agent -> promoted, no double spawn!).
        self.write_item("w-crash", state="ready", pane="w1:p-crash")
        self.herdr_state.write_text(json.dumps({
            "panes": [{"pane_id": "w1:p-crash", "agent": "agy", "agent_status": "working"}]
        }), encoding="utf-8")
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        self.assertEqual(self.load_item("w-crash")["state"], "running")
        self.assertEqual([c for c in self.read_jsonl(self.herdr_log) if c[:2] == ["tab", "create"]], [])

        # 3. 4 running authors -> 5th wanted item waits (6 cap with 2 reserved for reviews).
        for i in range(3):
            self.write_item(f"w-run-{i}", state="running", pane=f"w1:p-r{i}")
        self.write_item("w-wait", state="wanted", pane="")
        self.herdr_state.write_text(json.dumps({
            "panes": [{"pane_id": p, "agent": "agy", "agent_status": "working"}
                      for p in ("w1:p-crash", "w1:p-r0", "w1:p-r1", "w1:p-r2")]
        }), encoding="utf-8")
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        self.assertEqual(self.load_item("w-wait")["state"], "wanted")
        self.assertIn("cap", self.load_item("w-wait")["wait_reason"])

        # 4. Outages do nothing without recording false exceptions.
        self.assertEqual(self.run_cmd("advance", env=self.env(FAKE_HERDR_FAIL_LIST="1")).returncode, 0)
        self.assertNotIn("exception", self.load_item("w-wait"))

    # spec: specs/ap/worker.md#R12
    def test_running_dead_cli_restarts_fresh_once_while_live_process_kept(self):
        # Planted fault #2 (CLI killed inside living pane) & #3 (pane shows done while command runs).
        self.write_item("w-dead", state="running", pane="w1:p-dead")
        self.write_item("w-cmd", state="running", pane="w1:p-cmd")
        self.herdr_state.write_text(json.dumps({
            "panes": [{"pane_id": "w1:p-dead"}, {"pane_id": "w1:p-cmd"}],
            "agents": [],
            "procs": {
                "w1:p-dead": {"shell_pid": 100, "foreground_processes": []},
                "w1:p-cmd": {"shell_pid": 101, "foreground_processes": [{"pid": 202, "name": "cargo"}]},
            },
            "next_id": 30,
        }), encoding="utf-8")
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        # w-cmd kept untouched; w-dead closed old pane and started fresh attempt in new pane w1:p30.
        self.assertEqual(self.load_item("w-cmd")["pane"], "w1:p-cmd")
        self.assertEqual(self.load_item("w-cmd")["attempts"], 1)
        dead_rec = self.load_item("w-dead")
        self.assertEqual(dead_rec["attempts"], 2)
        self.assertEqual(dead_rec["pane"], "w1:p30")
        self.assertIn(["pane", "close", "w1:p-dead"], self.read_jsonl(self.herdr_log))

        # Second CLI death -> exception.
        self.herdr_state.write_text(json.dumps({
            "panes": [{"pane_id": "w1:p30"}, {"pane_id": "w1:p-cmd"}],
            "agents": [],
            "procs": {
                "w1:p30": {"shell_pid": 102, "foreground_processes": []},
                "w1:p-cmd": {"shell_pid": 101, "foreground_processes": [{"pid": 202, "name": "cargo"}]},
            },
        }), encoding="utf-8")
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        self.assertEqual(self.load_item("w-dead")["state"], "exception")

    # spec: specs/ap/worker.md#R13
    def test_handed_in_archives_closes_pane_pushes_and_opens_pr_from_host(self):
        _, res = self.write_item("w-hand", state="running", pane="w1:p-hand", branch="lc/hand")
        res.write_text("STATUS: green\n", encoding="utf-8")
        self.herdr_state.write_text(json.dumps({
            "panes": [{"pane_id": "w1:p-hand", "agent": "agy", "agent_status": "idle"}]
        }), encoding="utf-8")
        p = self.run_cmd("advance")
        self.assertEqual(p.returncode, 0, p.stderr)
        rec = self.load_item("w-hand")
        self.assertEqual(rec["state"], "checked")
        self.assertEqual(rec["pane"], "")
        self.assertEqual(rec["pull_request"], 991)
        self.assertTrue(Path(rec["archive_dir"]).is_dir())
        self.assertIn(["pane", "close", "w1:p-hand"], self.read_jsonl(self.herdr_log))
        git_calls = [c["argv"] for c in self.read_jsonl(self.git_log)]
        self.assertTrue(any("push" in c and "lc/hand" in c for c in git_calls), git_calls)
        gh_calls = [c["argv"] for c in self.read_jsonl(self.gh_log)]
        self.assertTrue(any(c[:3] == ["pr", "create", "--draft"] for c in gh_calls), gh_calls)

    # spec: specs/ap/worker.md#R14
    def test_checked_starts_cross_family_review_with_since_and_routes_red_or_conflict_to_repair(self):
        head, prev = "1" * 40, "0" * 40
        goal = self.root / "goal.md"
        goal.write_text("goal", encoding="utf-8")
        self.write_item("w-chk", state="checked", pane="", pull_request=967,
                        author_family="google", goal_file=str(goal), last_reviewed_head=prev)
        self.write_item("w-red", state="checked", pane="", pull_request=968)
        self.gh_state.write_text(json.dumps({
            "967": {"state": "OPEN", "headRefOid": head, "mergeable": "MERGEABLE", "isDraft": True,
                    "statusCheckRollup": [{"name": "rust", "conclusion": "SUCCESS"}]},
            "968": {"state": "OPEN", "headRefOid": head, "mergeable": "MERGEABLE", "isDraft": True,
                    "statusCheckRollup": [{"name": "rust", "conclusion": "FAILURE"}]},
        }), encoding="utf-8")
        self.herdr_state.write_text(json.dumps({"panes": []}), encoding="utf-8")
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        time.sleep(0.15)
        self.assertEqual(self.load_item("w-chk")["state"], "in_review")
        self.assertEqual(self.load_item("w-red")["state"], "repair")
        reviews = self.read_jsonl(self.review_log)
        self.assertEqual(len(reviews), 1)
        self.assertEqual(reviews[0][reviews[0].index("--runtime") + 1], "codex")
        self.assertEqual(reviews[0][reviews[0].index("--since") + 1], prev)

    # spec: specs/ap/worker.md#R15
    # spec: specs/ap/worker.md#R16
    def test_in_review_and_repair_spawns_fresh_worker_at_most_twice(self):
        head = "2" * 40
        _, res = self.write_item("w-rep", state="in_review", pane="", pull_request=970, rounds=0)
        res.write_text("STATUS: green\n", encoding="utf-8")
        self.herdr_state.write_text(json.dumps({"panes": [], "next_id": 40}), encoding="utf-8")
        self.gh_state.write_text(json.dumps({
            "970": {"state": "OPEN", "headRefOid": head, "mergeable": "MERGEABLE", "isDraft": True,
                    "statusCheckRollup": [{"name": "rust", "conclusion": "SUCCESS"}]}
        }), encoding="utf-8")
        self.ont_state.write_text(json.dumps({
            "review": [ont_obj("review", "rev-1", {
                "repository": "park-kyungchan/lifecycle-platform", "pull_request": 970, "head": head,
                "status": "closed", "verdict": "repair", "report": "/tmp/r1.md", "closed_at": iso_ago(20),
            })],
            "merge": [],
        }), encoding="utf-8")
        # Pass 1: in_review -> repair. Pass 2: repair -> fresh worker in new pane w1:p40!
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        self.assertEqual(self.load_item("w-rep")["state"], "repair")
        self.assertEqual(self.load_item("w-rep")["last_reviewed_head"], head)
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        rec = self.load_item("w-rep")
        self.assertEqual(rec["state"], "running")
        self.assertEqual(rec["rounds"], 1)
        self.assertEqual(rec["pane"], "w1:p40")
        self.assertFalse(res.exists())

        # Third repair (rounds already 2) -> exception.
        rec["state"], rec["rounds"] = "repair", 2
        (self.state_dir / "w-rep.json").write_text(json.dumps(rec), encoding="utf-8")
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        self.assertEqual(self.load_item("w-rep")["state"], "exception")

    # spec: specs/ap/worker.md#R17
    def test_landing_guards_new_commit_after_acceptance_holds_overlaps_and_conflicts(self):
        head_ok, head_new = "3" * 40, "4" * 40
        # Planted fault #6: new commit pushed after acceptance -> refuses to land, exception!
        self.write_item("w-drift", state="landing", pane="", pull_request=975, accepted_head=head_ok)
        # Held item -> never lands, exception!
        self.write_item("w-held", state="landing", pane="", pull_request=971, accepted_head=head_ok, hold="owner word")
        # Clean overlap -> approved!
        self.write_item("w-ov", state="landing", pane="", pull_request=973, accepted_head=head_ok, session="lead-1")
        # Failed landing -> fresh repair worker merges trunk!
        self.write_item("w-fail", state="landing", pane="", pull_request=968, accepted_head=head_ok)
        self.herdr_state.write_text(json.dumps({"panes": []}), encoding="utf-8")
        self.gh_state.write_text(json.dumps({
            "975": {"state": "OPEN", "headRefOid": head_new, "mergeable": "MERGEABLE", "isDraft": False, "statusCheckRollup": []},
            "971": {"state": "OPEN", "headRefOid": head_ok, "mergeable": "MERGEABLE", "isDraft": False, "statusCheckRollup": []},
            "973": {"state": "OPEN", "headRefOid": head_ok, "mergeable": "MERGEABLE", "isDraft": False, "statusCheckRollup": []},
            "968": {"state": "OPEN", "headRefOid": head_ok, "mergeable": "MERGEABLE", "isDraft": False, "statusCheckRollup": []},
        }), encoding="utf-8")
        self.ont_state.write_text(json.dumps({
            "review": [],
            "merge": [
                ont_obj("merge", "m-973", {"repository": "park-kyungchan/lifecycle-platform", "pull_request": 973,
                                           "head": head_ok, "status": "closed", "outcome": "needs_approval",
                                           "overlap_files": 2, "overlap_guarded": True, "detail": "", "closed_at": iso_ago(30)}),
                ont_obj("merge", "m-968", {"repository": "park-kyungchan/lifecycle-platform", "pull_request": 968,
                                           "head": head_ok, "status": "closed", "outcome": "conflict", "closed_at": iso_ago(30)}),
            ],
        }), encoding="utf-8")
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        self.assertEqual(self.load_item("w-drift")["state"], "exception")
        self.assertIn("after acceptance", self.load_item("w-drift")["exception"]["reason"])
        self.assertEqual(self.load_item("w-held")["state"], "exception")
        self.assertEqual(self.load_item("w-fail")["state"], "repair")
        approves = [c for c in self.read_jsonl(self.ap_log) if c["argv"] == ["merge", "approve"]]
        self.assertEqual(len(approves), 1)
        self.assertEqual(json.loads(approves[0]["stdin"])["merge"], "m-973")

    # spec: specs/ap/worker.md#R18
    def test_exception_escalates_once_after_10_minutes_and_cleaning_moves_to_gone(self):
        self.write_item("w-old", state="exception", pane="",
                        exception={"reason": "stuck", "default": "wait", "at": iso_ago(700), "finding_opened": False})
        self.write_item("w-clean", state="cleaning", pane="", branch="lc/done")
        self.herdr_state.write_text(json.dumps({"panes": []}), encoding="utf-8")
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        self.assertTrue(self.load_item("w-old")["exception"]["finding_opened"])
        self.assertEqual(self.load_item("w-clean")["state"], "gone")
        applies = [c for c in self.read_jsonl(self.ont_log) if c["argv"] == ["action", "apply"]]
        self.assertEqual(len(applies), 1)
        self.assertEqual(json.loads(applies[0]["body"])["action_type"], "open_finding")
        self.assertEqual(json.loads(applies[0]["body"])["role"], "dispatch")
        # Second pass does NOT reopen finding.
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        self.assertEqual(len([c for c in self.read_jsonl(self.ont_log) if c["argv"] == ["action", "apply"]]), 1)

    # spec: specs/ap/worker.md#R19
    def test_stats_reports_delay_orphans_past_limit_and_stopped_timer_heartbeat(self):
        self.assertEqual(self.run_cmd("stats", "--hours", "0").returncode, 2)
        self.write_item(
            "w-h1", state="gone", done="MERGED",
            handovers=[
                {"at": iso_ago(300), "ended_at": iso_ago(310), "delay_seconds": 10.0, "kind": "review"},
                {"at": iso_ago(200), "ended_at": iso_ago(230), "delay_seconds": 30.0, "kind": "merge_request"},
                {"at": iso_ago(100), "ended_at": iso_ago(220), "delay_seconds": 120.0, "kind": "approve"},
            ],
        )
        _, r_orph = self.write_item("w-orph", state="running")
        r_orph.write_text("STATUS: green\n", encoding="utf-8")
        old_ts = time.time() - 400
        os.utime(r_orph, (old_ts, old_ts))
        # Item waiting past its state limit without an exception.
        self.write_item("w-late", state="checked", state_at=iso_ago(1500))
        # Planted fault #8: timer stopped -> stale heartbeat flagged by stats!
        (self.state_dir / "advance.heartbeat").write_text(json.dumps({"at": iso_ago(500), "epoch": int(time.time()) - 500}), encoding="utf-8")
        proc = self.run_cmd("stats", "--hours", "2")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        out = proc.stdout.strip()
        self.assertIn("count=3", out)
        self.assertIn("p50=30.0s", out)
        self.assertIn("p95=120.0s", out)
        self.assertIn("orphans=1", out)
        self.assertIn("timer_stale=1", out)
        self.assertNotIn("max_past_limit=0.0s", out)

    # spec: specs/ap/worker.md#R20
    def test_systemd_service_and_timer_files(self):
        svc = SERVICE.read_text(encoding="utf-8")
        tmr = TIMER.read_text(encoding="utf-8")
        for line in ("Type=oneshot", "ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-worker advance",
                     "Slice=agents.slice", "Nice=10", "Environment=ONT_ROLE=dispatch", "NoNewPrivileges=yes", "ProtectSystem=full"):
            self.assertIn(line, svc)
        for line in ("OnBootSec=1min", "OnUnitInactiveSec=1min", "AccuracySec=1s", "WantedBy=timers.target"):
            self.assertIn(line, tmr)


if __name__ == "__main__":
    unittest.main()
