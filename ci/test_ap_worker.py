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
REVIEW_SCRIPT = REPO / "scripts" / "ap-worker-review"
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
        if os.environ.get("FAKE_HERDR_FAIL_CLOSE") == "1":
            sys.stderr.write("pane close failed\\n")
            sys.exit(1)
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
    if len(sys.argv) >= 3 and sys.argv[1] == "review" and sys.argv[2] == "start":
        print(json.dumps({"review": {"object_type": "review", "native_key": "rev-fake-1"}}))
        sys.exit(0)
    if len(sys.argv) >= 3 and sys.argv[1] == "review" and sys.argv[2] == "close":
        print(json.dumps({"closed": True}))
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
    if os.environ.get("FAKE_GH_SLEEP"):
        import time
        time.sleep(float(os.environ["FAKE_GH_SLEEP"]))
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
    if os.environ.get("FAKE_GIT_REAL") == "1":
        real_git = shutil.which("git", path="/usr/bin:/bin") or "/usr/bin/git"
        os.execv(real_git, [real_git, *args])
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
    if "merge-base" in args:
        rc = int(os.environ.get("FAKE_GIT_MERGE_BASE_RC", "0"))
        if rc == 0 and "--is-ancestor" not in args:
            print(os.environ.get("FAKE_GIT_MERGE_BASE_OUT", "0" * 40))
        sys.exit(rc)
    if "diff" in args:
        rc = int(os.environ.get("FAKE_GIT_DIFF_RC", "0"))
        if rc != 0:
            sys.stderr.write("fatal: bad object\\n")
            sys.exit(rc)
        if os.environ.get("FAKE_GIT_DIFF_EMPTY") == "1":
            sys.exit(0)
        dfile = os.environ.get("FAKE_GIT_DIFF_FILE")
        if dfile:
            sys.stdout.write(Path(dfile).read_text(encoding="utf-8"))
        else:
            print("diff --git a/foo.py b/foo.py\\n--- a/foo.py\\n+++ b/foo.py\\n@@ -1 +1 @@\\n-old\\n+new\\n")
        sys.exit(0)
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

FAKE_SYSTEMD_RUN = textwrap.dedent(
    """\
    #!/usr/bin/env python3
    import json, os, subprocess, sys
    from pathlib import Path
    log = Path(os.environ["FAKE_SYSTEMD_LOG"])
    state_file = Path(os.environ["FAKE_SYSTEMD_STATE"])
    args = sys.argv[1:]
    with log.open("a", encoding="utf-8") as fh:
        fh.write(json.dumps({"cmd": "systemd-run", "args": args}) + "\\n")
    if os.environ.get("FAKE_SYSTEMD_FAIL") == "1":
        sys.stderr.write("systemd-run failed\\n")
        sys.exit(1)
    unit = args[args.index("--unit") + 1] if "--unit" in args else "anon"
    if not unit.endswith(".service"):
        unit += ".service"
    state = json.loads(state_file.read_text(encoding="utf-8"))
    state.setdefault("units", {})[unit] = "active"
    state_file.write_text(json.dumps(state), encoding="utf-8")
    if "--" in args:
        cmd = args[args.index("--") + 1:]
        if os.environ.get("FAKE_SYSTEMD_EXEC") == "1":
            proc = subprocess.run(cmd, env=dict(os.environ), capture_output=True, text=True)
            if proc.returncode != 0:
                sys.stderr.write(proc.stderr)
                sys.exit(proc.returncode)
    sys.exit(0)
    """
)

FAKE_SYSTEMCTL = textwrap.dedent(
    """\
    #!/usr/bin/env python3
    import json, os, sys
    from pathlib import Path
    log = Path(os.environ["FAKE_SYSTEMD_LOG"])
    state_file = Path(os.environ["FAKE_SYSTEMD_STATE"])
    args = sys.argv[1:]
    with log.open("a", encoding="utf-8") as fh:
        fh.write(json.dumps({"cmd": "systemctl", "args": args}) + "\\n")
    if os.environ.get("FAKE_SYSTEMCTL_FAIL") == "1":
        sys.stderr.write("systemctl failed\\n")
        sys.exit(1)
    state = json.loads(state_file.read_text(encoding="utf-8"))
    units = state.setdefault("units", {})
    if args[:1] == ["show"] and args:
        unit = args[-1]
        print(units.get(unit, "inactive"))
        sys.exit(0)
    if args[:1] == ["stop"] and len(args) >= 2:
        units[args[1]] = "inactive"
        state_file.write_text(json.dumps(state), encoding="utf-8")
        sys.exit(0)
    sys.exit(2)
    """
)

FAKE_ADHOC = textwrap.dedent(
    """\
    #!/usr/bin/env python3
    import json, os, sys
    from pathlib import Path
    args = sys.argv[1:]
    log = os.environ.get("FAKE_ADHOC_LOG")
    if log:
        with Path(log).open("a", encoding="utf-8") as fh:
            fh.write(json.dumps(args) + "\\n")
    out = Path(args[args.index("--out") + 1])
    if "FAKE_ADHOC_RAW_TEXT" in os.environ:
        out.write_text(os.environ["FAKE_ADHOC_RAW_TEXT"], encoding="utf-8")
    else:
        verdict = os.environ.get("FAKE_ADHOC_VERDICT", "accept")
        head = os.environ.get("FAKE_ADHOC_HEAD", "1" * 40)
        body = "foo.py:1 defect found" if verdict == "repair" else "Looks good."
        out.write_text(f"Verdict: {verdict}\\n{head}\\n\\n{body}\\n", encoding="utf-8")
    sys.exit(int(os.environ.get("FAKE_ADHOC_RC", "0")))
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
        self.systemd_state = self.root / "systemd-state.json"
        self.systemd_log = self.root / "systemd.log"
        self.adhoc_log = self.root / "adhoc.log"
        self.herdr_state.write_text(
            json.dumps({"panes": [{"pane_id": "w0:existing", "agent": "agy", "agent_status": "working"}], "next_id": 10}),
            encoding="utf-8",
        )
        self.gh_state.write_text(json.dumps({}), encoding="utf-8")
        self.ont_state.write_text(json.dumps({"review": [], "merge": []}), encoding="utf-8")
        self.systemd_state.write_text(json.dumps({"units": {}}), encoding="utf-8")
        for name, body in (
            ("herdr", FAKE_HERDR), ("ag-a", FAKE_AG_A), ("ap", FAKE_AP),
            ("gh", FAKE_GH), ("ont", FAKE_ONT), ("git", FAKE_GIT), ("ap-review", FAKE_REVIEW),
            ("systemd-run", FAKE_SYSTEMD_RUN), ("systemctl", FAKE_SYSTEMCTL), ("fake-adhoc", FAKE_ADHOC),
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
            "AP_WORKER_ADHOC_CMD": str(self.bin_dir / "fake-adhoc"),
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
            "FAKE_SYSTEMD_STATE": str(self.systemd_state),
            "FAKE_SYSTEMD_LOG": str(self.systemd_log),
            "FAKE_ADHOC_LOG": str(self.adhoc_log),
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
        # Planted fault #4: Lead session killed (no HERDR_ENV) with open item -> advance carries it forward.
        self.write_item("w-leadless", state="repair", pane="", rounds=0)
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
    def test_all_five_scripts_executable_and_within_line_budgets(self):
        for path, cap in ((SCRIPT, 150), (START_SCRIPT, 150), (CLEAN_SCRIPT, 150), (REVIEW_SCRIPT, 150), (ADVANCE_SCRIPT, 300)):
            self.assertTrue(path.is_file(), str(path))
            self.assertTrue(os.access(path, os.X_OK), str(path))
            n = len(path.read_text(encoding="utf-8").splitlines())
            self.assertLessEqual(n, cap, f"{path.name}: {n} > {cap}")

    # spec: specs/ap/worker.md#R11
    def test_advance_lock_ready_restart_recovery_and_outages(self):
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

        # 3. Unknown/unused state (e.g. removed 'wanted') becomes an exception rather than hanging.
        self.write_item("w-obsolete", state="wanted", pane="")
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        self.assertEqual(self.load_item("w-obsolete")["state"], "exception")

        # 4. Outages do nothing without recording false exceptions.
        self.assertEqual(self.run_cmd("advance", env=self.env(FAKE_HERDR_FAIL_LIST="1")).returncode, 0)
        self.assertNotIn("exception", self.load_item("w-crash"))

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

        # Repair worker (attempts already 2, step_restarts=0) still gets one restart if its CLI dies!
        self.write_item("w-rep-dead", state="running", pane="w1:p-rd", attempts=2, rounds=1, step_restarts=0)
        self.herdr_state.write_text(json.dumps({
            "panes": [{"pane_id": "w1:p-rd"}, {"pane_id": "w1:p-cmd"}], "agents": [],
            "procs": {
                "w1:p-rd": {"shell_pid": 105, "foreground_processes": []},
                "w1:p-cmd": {"shell_pid": 101, "foreground_processes": [{"pid": 202, "name": "cargo"}]},
            },
            "next_id": 35,
        }), encoding="utf-8")
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        self.assertEqual(self.load_item("w-rep-dead")["state"], "running")
        self.assertEqual(self.load_item("w-rep-dead")["pane"], "w1:p35")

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
        self.assertEqual(self.run_cmd("advance", env=self.env(FAKE_SYSTEMD_EXEC="1")).returncode, 0)
        rec = self.load_item("w-chk")
        self.assertEqual(rec["state"], "in_review")
        self.assertTrue(rec.get("review_unit", "").endswith(".service"), rec)
        self.assertNotIn("review_pid", rec)
        self.assertEqual(self.load_item("w-red")["state"], "repair")
        reviews = self.read_jsonl(self.review_log)
        self.assertEqual(len(reviews), 1)
        self.assertEqual(reviews[0][reviews[0].index("--runtime") + 1], "codex")
        self.assertEqual(reviews[0][reviews[0].index("--since") + 1], prev)
        sd_calls = [c for c in self.read_jsonl(self.systemd_log) if c["cmd"] == "systemd-run"]
        self.assertEqual(len(sd_calls), 1)
        self.assertIn("--unit", sd_calls[0]["args"])
        self.assertIn("--collect", sd_calls[0]["args"])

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

    # spec: specs/ap/worker.md#R12
    def test_live_worker_never_closed_past_old_idle_or_running_limit(self):
        # Blocking #3 / #1: a live agent working > 15m with stale cwd mtime is kept running (no file times).
        rec, _ = self.write_item("w-long", state="running", pane="w1:p-long",
                                 started_at=iso_ago(1200), step_started_at=iso_ago(1200))
        old = time.time() - 3600
        os.utime(rec["cwd"], (old, old))
        # A live agent past the 90m running limit becomes an exception WITHOUT closing its pane or restarting!
        self.write_item("w-over", state="running", pane="w1:p-over",
                        started_at=iso_ago(6000), step_started_at=iso_ago(6000))
        self.herdr_state.write_text(json.dumps({
            "panes": [
                {"pane_id": "w1:p-long", "agent": "agy", "agent_status": "working"},
                {"pane_id": "w1:p-over", "agent": "agy", "agent_status": "working"},
            ],
            "next_id": 50,
        }), encoding="utf-8")
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        self.assertEqual(self.load_item("w-long")["state"], "running")
        self.assertEqual(self.load_item("w-long")["pane"], "w1:p-long")
        self.assertEqual(self.load_item("w-over")["state"], "exception")
        self.assertEqual(self.load_item("w-over")["pane"], "w1:p-over")
        for call in self.read_jsonl(self.herdr_log):
            self.assertNotEqual(call[:2], ["pane", "close"], call)
            self.assertNotEqual(call[:2], ["tab", "create"], call)

    # spec: specs/ap/worker.md#R12
    # spec: specs/ap/worker.md#R16
    def test_never_starts_second_worker_before_pane_confirmed_closed_and_kept_pane_is_exception(self):
        # Blocking #4: failed pane close must NOT clear pane or call start.
        self.write_item("w-failclose", state="running", pane="w1:p-fc")
        # Kept pane needing restart must NOT start a second worker and becomes an exception.
        self.write_item("w-kept", state="running", pane="w1:p-kept", keep=True)
        # Kept pane still open at repair must NOT start a second worker and becomes an exception.
        self.write_item("w-kept-rep", state="repair", pane="w1:p-kr", keep=True, rounds=0)
        self.herdr_state.write_text(json.dumps({
            "panes": [{"pane_id": "w1:p-fc"}, {"pane_id": "w1:p-kept"}, {"pane_id": "w1:p-kr"}],
            "agents": [],
            "procs": {
                "w1:p-fc": {"shell_pid": 100, "foreground_processes": []},
                "w1:p-kept": {"shell_pid": 101, "foreground_processes": []},
            },
            "next_id": 60,
        }), encoding="utf-8")
        self.assertEqual(self.run_cmd("advance", env=self.env(FAKE_HERDR_FAIL_CLOSE="1")).returncode, 0)
        self.assertEqual(self.load_item("w-failclose")["pane"], "w1:p-fc")
        self.assertEqual(self.load_item("w-failclose")["state"], "running")
        self.assertEqual(self.load_item("w-kept")["state"], "exception")
        self.assertEqual(self.load_item("w-kept")["pane"], "w1:p-kept")
        self.assertEqual(self.load_item("w-kept-rep")["state"], "exception")
        self.assertEqual(self.load_item("w-kept-rep")["pane"], "w1:p-kr")
        self.assertEqual([c for c in self.read_jsonl(self.herdr_log) if c[:2] == ["tab", "create"]], [])

    # spec: specs/ap/worker.md#R11
    # spec: specs/ap/worker.md#R12
    # spec: specs/ap/worker.md#R16
    def test_failed_start_reloads_record_and_keeps_new_pane(self):
        # Blocking #4 / #5: start creates tab & writes ready with pane, then pane run fails -> advance reloads & keeps pane!
        self.write_item("w-failrun", state="repair", pane="", rounds=0)
        self.herdr_state.write_text(json.dumps({"panes": [], "next_id": 77}), encoding="utf-8")
        self.assertEqual(self.run_cmd("advance", env=self.env(FAKE_HERDR_FAIL_RUN="1")).returncode, 0)
        rec = self.load_item("w-failrun")
        self.assertEqual(rec["state"], "exception")
        self.assertEqual(rec["pane"], "w1:p77")

    # spec: specs/ap/worker.md#R13
    def test_handed_in_accepts_only_exact_status_green(self):
        # Blocking #6: only exact first line 'STATUS: green' passes; substring 'not green' becomes exception!
        for idx, line in enumerate(("STATUS: not green", "RESULT: not green, tests fail", "status: green", "STATUS: green (partial)")):
            _, res = self.write_item(f"w-bad-{idx}", state="running", pane="")
            res.write_text(f"{line}\n", encoding="utf-8")
        _, ok_res = self.write_item("w-exact-ok", state="running", pane="")
        ok_res.write_text("STATUS: green\n", encoding="utf-8")
        self.herdr_state.write_text(json.dumps({"panes": []}), encoding="utf-8")
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        for idx in range(4):
            self.assertEqual(self.load_item(f"w-bad-{idx}")["state"], "exception", f"w-bad-{idx}")
        self.assertEqual(self.load_item("w-exact-ok")["state"], "cleaning")

    # spec: specs/ap/worker.md#R14
    # spec: specs/ap/worker.md#R15
    def test_review_launch_failure_is_exception_and_in_review_tracks_unit_and_limits(self):
        head = "5" * 40
        # Blocking #1: when review cannot start (systemd-run fails), item becomes exception immediately!
        self.write_item("w-revfail", state="checked", pane="", pull_request=980, author_family="google")
        self.gh_state.write_text(json.dumps({
            "980": {"state": "OPEN", "headRefOid": head, "mergeable": "MERGEABLE", "isDraft": True,
                    "statusCheckRollup": [{"name": "rust", "conclusion": "SUCCESS"}]},
            "981": {"state": "OPEN", "headRefOid": head, "mergeable": "MERGEABLE", "isDraft": True,
                    "statusCheckRollup": [{"name": "rust", "conclusion": "SUCCESS"}]},
        }), encoding="utf-8")
        self.herdr_state.write_text(json.dumps({"panes": []}), encoding="utf-8")
        self.assertEqual(self.run_cmd("advance", env=self.env(FAKE_SYSTEMD_FAIL="1")).returncode, 0)
        self.assertEqual(self.load_item("w-revfail")["state"], "exception")

        # Blocking #2: in_review checks review_unit via systemctl; timed-out active unit is stopped before retry.
        self.write_item("w-revto", state="in_review", pane="", pull_request=981, author_family="google",
                        review_unit="ap-worker-review-w-revto-r1.service", review_round=1, review_runtime="codex",
                        state_at=iso_ago(1500))
        self.systemd_state.write_text(json.dumps({"units": {"ap-worker-review-w-revto-r1.service": "active"}}), encoding="utf-8")
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        sd_calls = self.read_jsonl(self.systemd_log)
        self.assertTrue(any(c["cmd"] == "systemctl" and c["args"] == ["stop", "ap-worker-review-w-revto-r1.service"] for c in sd_calls), sd_calls)
        self.assertEqual(self.load_item("w-revto")["review_unit"], "ap-worker-review-w-revto-r2.service")

    # spec: specs/ap/worker.md#R11
    # spec: specs/ap/worker.md#R14
    def test_timeout_malformed_record_isolation_and_state_limits(self):
        # Decision (7): bad record does not stop later items; hanging external command times out; checked wait past limit -> exception!
        self.state_dir.mkdir(parents=True, exist_ok=True)
        (self.state_dir / "a-bad.json").write_text(json.dumps({"key": "a-bad", "state": "running"}) + "\n", encoding="utf-8")
        self.write_item("b-checked-old", state="checked", pane="", pull_request=982,
                        author_family="google", state_at=iso_ago(1500))
        _, res_ok = self.write_item("c-good", state="running", pane="")
        res_ok.write_text("STATUS: green\n", encoding="utf-8")
        self.herdr_state.write_text(json.dumps({"panes": []}), encoding="utf-8")
        # gh sleeps past AP_WORKER_CMD_TIMEOUT=0.2 -> times out for b-checked-old, which is past checked limit -> exception; c-good still advances!
        self.assertEqual(self.run_cmd("advance", env=self.env(FAKE_GH_SLEEP="2", AP_WORKER_CMD_TIMEOUT="0.2")).returncode, 0)
        self.assertEqual(self.load_item("a-bad")["state"], "exception")
        self.assertEqual(self.load_item("b-checked-old")["state"], "exception")
        self.assertEqual(self.load_item("c-good")["state"], "cleaning")
        self.assertTrue((self.state_dir / "advance.heartbeat").is_file())

    # spec: specs/ap/worker.md#R21
    def test_ap_worker_review_enforces_policy_family_and_runs_without_fixed_paths(self):
        head = "6" * 40
        goal = self.root / "goal-990.md"
        goal.write_text("Goal text.", encoding="utf-8")
        self.gh_state.write_text(json.dumps({
            "990": {"state": "OPEN", "headRefOid": head, "title": "PR 990", "body": "Body",
                    "additions": 5, "deletions": 2, "changedFiles": 1, "headRefName": "lc/test"}
        }), encoding="utf-8")
        rec, _ = self.write_item("w-rev-cli", state="checked", pane="", pull_request=990,
                                 author_family="google", goal_file=str(goal), session="sess-990")
        rec_path = self.state_dir / "w-rev-cli.json"
        out_dir = self.root / "rev-out"
        # Same family (google reviewing google) must be refused with exit 2 and no ap/adhoc calls!
        same = self.run_cmd("review", "--record", str(rec_path), "--runtime", "agy", "--model", "gemini-4-neon-high",
                            "--out-dir", str(out_dir))
        self.assertEqual(same.returncode, 2, same.stderr)
        self.assertEqual(self.read_jsonl(self.adhoc_log), [])
        # Disallowed model refused with exit 2!
        disallowed = self.run_cmd("review", "--record", str(rec_path), "--runtime", "agy", "--model", "gemini-4-neon-xhigh",
                                  "--out-dir", str(out_dir))
        self.assertEqual(disallowed.returncode, 2, disallowed.stderr)
        # Valid cross-family review (openai reviewing google) succeeds with exit 0 on accept and writes prompt/report in out_dir!
        ok = self.run_cmd("review", "--record", str(rec_path), "--runtime", "codex", "--model", "gpt-6.2-sol",
                          "--effort", "high", "--out-dir", str(out_dir),
                          env=self.env(FAKE_ADHOC_VERDICT="accept", FAKE_ADHOC_HEAD=head))
        self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
        self.assertTrue((out_dir / f"pr990-r1-{head[:8]}.report.md").is_file())
        ap_calls = self.read_jsonl(self.ap_log)
        starts = [c for c in ap_calls if c["argv"] == ["review", "start"]]
        closes = [c for c in ap_calls if c["argv"] == ["review", "close"]]
        self.assertEqual(len(starts), 1)
        self.assertEqual(json.loads(starts[0]["stdin"])["session"], "sess-990")
        self.assertEqual(len(closes), 1)
        # Repair verdict exits 1!
        rep = self.run_cmd("review", "--record", str(rec_path), "--runtime", "codex", "--model", "gpt-6.2-sol",
                           "--effort", "high", "--round", "2", "--out-dir", str(out_dir),
                           env=self.env(FAKE_ADHOC_VERDICT="repair", FAKE_ADHOC_HEAD=head))
        self.assertEqual(rep.returncode, 1, rep.stdout + rep.stderr)

    # spec: specs/ap/worker.md#R21
    def test_review_refuses_failed_git_empty_diff_and_splits_large_file(self):
        head = "7" * 40
        self.gh_state.write_text(json.dumps({
            "992": {"state": "OPEN", "headRefOid": head, "title": "PR 992", "body": "Body",
                    "additions": 50, "deletions": 0, "changedFiles": 1, "headRefName": "lc/r2"}
        }), encoding="utf-8")
        self.write_item("w-gitfail", state="checked", pane="", pull_request=992, author_family="google")
        rec_path = self.state_dir / "w-gitfail.json"
        out_dir = self.root / "rev-gitfail"
        # Failed fetch, merge-base, diff, or empty diff must exit 2 BEFORE ap review start (both claude and codex).
        for rt, model, overrides in (
            ("claude", "opus", {"FAKE_GIT_FETCH_RC": "1"}),
            ("claude", "opus", {"FAKE_GIT_MERGE_BASE_RC": "128"}),
            ("claude", "opus", {"FAKE_GIT_DIFF_RC": "128"}),
            ("claude", "opus", {"FAKE_GIT_DIFF_EMPTY": "1"}),
            ("codex", "gpt-6.2-sol", {"FAKE_GIT_FETCH_RC": "1"}),
            ("codex", "gpt-6.2-sol", {"FAKE_GIT_MERGE_BASE_RC": "128"}),
            ("codex", "gpt-6.2-sol", {"FAKE_GIT_DIFF_RC": "128"}),
            ("codex", "gpt-6.2-sol", {"FAKE_GIT_DIFF_EMPTY": "1"}),
        ):
            p = self.run_cmd("review", "--record", str(rec_path), "--runtime", rt, "--model", model,
                             "--out-dir", str(out_dir), env=self.env(FAKE_ADHOC_HEAD=head, **overrides))
            self.assertEqual(p.returncode, 2, f"{rt} {overrides}: {p.stdout} {p.stderr}")
        self.assertEqual(self.read_jsonl(self.ap_log), [])
        self.assertEqual(self.read_jsonl(self.adhoc_log), [])

        # Large file diff (> 95,000 chars) must be split across multiple parts, never truncated with [cut:.
        big_diff = self.root / "big.diff"
        lines = ["diff --git a/big.py b/big.py\n--- a/big.py\n+++ b/big.py\n@@ -1 +1,2000 @@\n"]
        lines.extend(f"+line_{i:05d}_" + ("x" * 60) + "\n" for i in range(1800))
        lines.append("+END_MARKER_MUST_NOT_BE_CUT\n")
        big_diff.write_text("".join(lines), encoding="utf-8")
        ok = self.run_cmd("review", "--record", str(rec_path), "--runtime", "claude", "--model", "opus",
                          "--out-dir", str(out_dir),
                          env=self.env(FAKE_ADHOC_VERDICT="accept", FAKE_ADHOC_HEAD=head,
                                       FAKE_GIT_DIFF_FILE=str(big_diff)))
        self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
        part_files = sorted(out_dir.glob(f"pr992-r1-{head[:8]}.p*.md"))
        self.assertGreaterEqual(len(part_files), 2, part_files)
        joined = "".join(pf.read_text(encoding="utf-8") for pf in part_files)
        self.assertNotIn("[cut:", joined)
        self.assertIn("END_MARKER_MUST_NOT_BE_CUT", joined)

    # spec: specs/ap/worker.md#R21
    def test_review_requires_exact_first_line_verdict_head_and_zero_exit(self):
        head = "8" * 40
        other_head = "9" * 40
        self.gh_state.write_text(json.dumps({
            "993": {"state": "OPEN", "headRefOid": head, "title": "PR 993", "body": "Body",
                    "additions": 3, "deletions": 1, "changedFiles": 1, "headRefName": "lc/verdict"}
        }), encoding="utf-8")
        self.write_item("w-verdict", state="checked", pane="", pull_request=993, author_family="google")
        rec_path = self.state_dir / "w-verdict.json"
        out_dir = self.root / "rev-verdict"
        bad_cases = [
            (0, f"The report must begin with Verdict: accept or Verdict: repair.\n\nVerdict: repair\n{head}\n\nfoo.py:1 bug\n"),
            (0, f"I cannot give Verdict: accept, the diff is empty.\n{head}\n"),
            (0, f"Verdict: acceptable only if fixed\n{head}\n\nLooks ok.\n"),
            (0, f"Verdict: accept\n{other_head}\n\nLooks good.\n"),
            (0, "Verdict: accept\n"),
            (124, f"Verdict: accept\n{head}\n\nPartial output before timeout.\n"),
        ]
        for idx, (rc, raw_text) in enumerate(bad_cases, start=1):
            p = self.run_cmd("review", "--record", str(rec_path), "--runtime", "claude", "--model", "opus",
                             "--round", str(idx), "--out-dir", str(out_dir),
                             env=self.env(FAKE_ADHOC_RAW_TEXT=raw_text, FAKE_ADHOC_RC=str(rc)))
            self.assertEqual(p.returncode, 2, f"case {idx} rc={rc}: {p.stdout} {p.stderr}")
        closes = [json.loads(c["stdin"]) for c in self.read_jsonl(self.ap_log) if c["argv"] == ["review", "close"]]
        self.assertEqual(len(closes), len(bad_cases))
        self.assertTrue(all(c.get("verdict") == "abandoned" for c in closes), closes)

    # spec: specs/ap/worker.md#R21
    def test_review_since_falls_back_to_merge_base_after_trunk_merge(self):
        real_git = "/usr/bin/git"
        git_env = {**os.environ, "GIT_AUTHOR_NAME": "Test", "GIT_AUTHOR_EMAIL": "t@example.com",
                   "GIT_COMMITTER_NAME": "Test", "GIT_COMMITTER_EMAIL": "t@example.com"}
        bare = self.root / "origin.git"
        work = self.root / "real-clone"
        def g(cwd, *a):
            return subprocess.run([real_git, "-C", str(cwd), *a], env=git_env, check=True, capture_output=True, text=True).stdout.strip()
        subprocess.run([real_git, "init", "--bare", "-b", "main", str(bare)], check=True, capture_output=True)
        subprocess.run([real_git, "clone", str(bare), str(work)], check=True, capture_output=True)
        g(work, "checkout", "-b", "main")
        (work / "base.txt").write_text("base\n", encoding="utf-8")
        (work / "old_trunk.py").write_text("old trunk\n", encoding="utf-8")
        g(work, "add", "."); g(work, "commit", "-m", "base"); g(work, "push", "-u", "origin", "main")
        g(work, "checkout", "-b", "lc/feat")
        (work / "feat.py").write_text("v1\n", encoding="utf-8")
        g(work, "add", "."); g(work, "commit", "-m", "feat v1")
        c1 = g(work, "rev-parse", "HEAD")
        # Trunk moves ahead on main (adds trunk_unrelated.py, deletes old_trunk.py).
        g(work, "checkout", "main")
        (work / "trunk_unrelated.py").write_text("TRUNK_ONLY_CHANGE\n", encoding="utf-8")
        (work / "old_trunk.py").unlink()
        g(work, "add", "-A"); g(work, "commit", "-m", "trunk move"); g(work, "push", "origin", "main")
        # PR branch merges origin/main and adds commit c2.
        g(work, "checkout", "lc/feat")
        g(work, "merge", "--no-edit", "origin/main")
        (work / "feat.py").write_text("v1\nv2\n", encoding="utf-8")
        g(work, "add", "."); g(work, "commit", "-m", "feat v2"); g(work, "push", "-u", "origin", "lc/feat")
        c2 = g(work, "rev-parse", "HEAD")
        self.gh_state.write_text(json.dumps({
            "994": {"state": "OPEN", "headRefOid": c2, "title": "PR 994", "body": "Body",
                    "additions": 2, "deletions": 0, "changedFiles": 1, "headRefName": "lc/feat"}
        }), encoding="utf-8")
        out_dir = self.root / "rev-since"
        p1 = self.run_cmd("review", "994", "--repo", "park-kyungchan/lifecycle-platform", "--clone", str(work),
                          "--author", "google", "--runtime", "claude", "--model", "opus",
                          "--since", c1, "--out-dir", str(out_dir),
                          env=self.env(FAKE_GIT_REAL="1", FAKE_ADHOC_VERDICT="accept", FAKE_ADHOC_HEAD=c2))
        self.assertEqual(p1.returncode, 0, p1.stdout + p1.stderr)
        prompt1 = (out_dir / f"pr994-r1-{c2[:8]}.p1.md").read_text(encoding="utf-8")
        self.assertIn("feat.py", prompt1)
        self.assertNotIn("TRUNK_ONLY_CHANGE", prompt1)
        self.assertNotIn("old_trunk.py", prompt1)
        self.assertIn("full PR", prompt1)

        # Without another trunk merge, commit c3 with --since c2 IS reviewed incrementally!
        (work / "feat_fix.py").write_text("FIX_ONLY_CHANGE\n", encoding="utf-8")
        g(work, "add", "."); g(work, "commit", "-m", "feat fix"); g(work, "push", "origin", "lc/feat")
        c3 = g(work, "rev-parse", "HEAD")
        self.gh_state.write_text(json.dumps({
            "994": {"state": "OPEN", "headRefOid": c3, "title": "PR 994", "body": "Body",
                    "additions": 3, "deletions": 0, "changedFiles": 2, "headRefName": "lc/feat"}
        }), encoding="utf-8")
        p2 = self.run_cmd("review", "994", "--repo", "park-kyungchan/lifecycle-platform", "--clone", str(work),
                          "--author", "google", "--runtime", "claude", "--model", "opus", "--round", "2",
                          "--since", c2, "--out-dir", str(out_dir),
                          env=self.env(FAKE_GIT_REAL="1", FAKE_ADHOC_VERDICT="accept", FAKE_ADHOC_HEAD=c3))
        self.assertEqual(p2.returncode, 0, p2.stdout + p2.stderr)
        prompt2 = (out_dir / f"pr994-r2-{c3[:8]}.p1.md").read_text(encoding="utf-8")
        self.assertIn("FIX_ONLY_CHANGE", prompt2)
        self.assertNotIn("diff --git a/feat.py", prompt2)
        self.assertIn("incremental", prompt2.lower())

    # spec: specs/ap/worker.md#R11
    # spec: specs/ap/worker.md#R18
    def test_herdr_outage_still_enforces_limits_escalates_and_advances_non_pane_states(self):
        head = "a" * 40
        # 1. Fresh running item within limit -> untouched (no false exception, no pane close).
        self.write_item("w-ok-run", state="running", pane="w1:p-ok", started_at=iso_ago(60), step_started_at=iso_ago(60), state_at=iso_ago(60))
        # 2. Running item past deadline -> exception.
        self.write_item("w-past-run", state="running", pane="w1:p-old", started_at=iso_ago(6000), step_started_at=iso_ago(6000), state_at=iso_ago(6000))
        # 3. Ready item past limit -> exception.
        self.write_item("w-past-ready", state="ready", pane="w1:p-rdy", started_at=iso_ago(300), state_at=iso_ago(300))
        # 4. Landing item past limit (with gh failing or queued merge) -> exception.
        self.write_item("w-past-land", state="landing", pane="", pull_request=995, accepted_head=head, state_at=iso_ago(1200))
        # 5. Checked item with green rust -> advances to in_review despite Herdr outage!
        self.write_item("w-chk-go", state="checked", pane="", pull_request=996, author_family="google", state_at=iso_ago(30))
        # 6. Existing exception older than 600s -> escalated via open_finding despite Herdr outage!
        self.write_item("w-exc-old", state="exception", pane="",
                        exception={"reason": "stuck earlier", "default": "wait", "at": iso_ago(700), "finding_opened": False})
        self.gh_state.write_text(json.dumps({
            "995": {"state": "OPEN", "headRefOid": head, "mergeable": "MERGEABLE", "isDraft": False, "statusCheckRollup": []},
            "996": {"state": "OPEN", "headRefOid": head, "mergeable": "MERGEABLE", "isDraft": True,
                    "statusCheckRollup": [{"name": "rust", "conclusion": "SUCCESS"}]},
        }), encoding="utf-8")
        self.ont_state.write_text(json.dumps({
            "review": [],
            "merge": [ont_obj("merge", "m-995", {"repository": "park-kyungchan/lifecycle-platform", "pull_request": 995,
                                                 "head": head, "status": "queued"})],
        }), encoding="utf-8")
        p = self.run_cmd("advance", env=self.env(FAKE_HERDR_FAIL_LIST="1"))
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(self.load_item("w-ok-run")["state"], "running")
        self.assertNotIn("exception", self.load_item("w-ok-run"))
        self.assertEqual(self.load_item("w-past-run")["state"], "exception")
        self.assertEqual(self.load_item("w-past-ready")["state"], "exception")
        self.assertEqual(self.load_item("w-past-land")["state"], "exception")
        self.assertEqual(self.load_item("w-chk-go")["state"], "in_review")
        self.assertTrue(self.load_item("w-exc-old")["exception"]["finding_opened"])
        applies = [c for c in self.read_jsonl(self.ont_log) if c["argv"] == ["action", "apply"]]
        self.assertEqual(len(applies), 1)
        self.assertTrue((self.state_dir / "advance.heartbeat").is_file())
        for call in self.read_jsonl(self.herdr_log):
            self.assertNotIn(call[:2], (["pane", "close"], ["tab", "create"]))

    # spec: specs/ap/worker.md#R4
    def test_start_reusing_key_begins_fresh_record_without_stale_pr_or_rounds(self):
        # Prior finished item K landed as PR 100 and went to gone.
        self.write_item("k-reuse", state="gone", done="MERGED", pane="", pull_request=100, rounds=2,
                        accepted_head="9" * 40, hold="old hold", merge_failures=1, review_round=3,
                        original_brief="/old/brief.md", last_reviewed_head="8" * 40)
        self.herdr_state.write_text(json.dumps({"panes": [], "next_id": 80}), encoding="utf-8")
        new_brief = self.root / "new-reuse.brief.md"
        new_brief.write_text("new task", encoding="utf-8")
        new_res = self.root / "new-reuse.result.md"
        wt2 = self.work_root / "wt-reuse-2"
        wt2.mkdir()
        p = self.run_cmd("start", "--key", "k-reuse", "--model", "gemini-helium-high",
                         "--brief", str(new_brief), "--result", str(new_res),
                         "--cwd", str(wt2), "--worktree", str(wt2), "--branch", "lc/new-reuse")
        self.assertEqual(p.returncode, 0, p.stderr)
        rec = self.load_item("k-reuse")
        for stale in ("pull_request", "rounds", "accepted_head", "hold", "merge_failures", "review_round", "last_reviewed_head"):
            self.assertNotIn(stale, rec, f"stale field {stale} leaked into reused key")
        self.assertEqual(rec["original_brief"], str(new_brief.resolve()))
        self.assertEqual(rec["attempts"], 1)

        # Handing in green must push lc/new-reuse and open a NEW PR (991), NOT read old PR 100 as MERGED!
        new_res.write_text("STATUS: green\n", encoding="utf-8")
        self.gh_state.write_text(json.dumps({
            "100": {"state": "MERGED", "headRefOid": "9" * 40, "mergeable": "UNKNOWN", "isDraft": False, "statusCheckRollup": []},
            "991": {"state": "OPEN", "headRefOid": "a" * 40, "mergeable": "MERGEABLE", "isDraft": True,
                    "statusCheckRollup": [{"name": "rust", "status": "IN_PROGRESS", "conclusion": None}]},
        }), encoding="utf-8")
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        rec2 = self.load_item("k-reuse")
        self.assertEqual(rec2["state"], "checked")
        self.assertEqual(rec2["pull_request"], 991)
        self.assertEqual(self.run_cmd("advance").returncode, 0)
        self.assertEqual(self.load_item("k-reuse")["state"], "checked")

        # Direct start over a non-gone record with a dead pane also begins a fresh record.
        self.write_item("k-reuse-exc", state="exception", pane="w1:dead", pull_request=100, rounds=2,
                        hold="old hold", original_brief="/old/brief.md")
        res2 = self.root / "new-reuse-exc.result.md"
        p2 = self.run_cmd("start", "--key", "k-reuse-exc", "--model", "gemini-helium-high",
                          "--brief", str(new_brief), "--result", str(res2), "--cwd", str(wt2))
        self.assertEqual(p2.returncode, 0, p2.stderr)
        rec_exc = self.load_item("k-reuse-exc")
        for stale in ("pull_request", "rounds", "hold"):
            self.assertNotIn(stale, rec_exc)
        self.assertEqual(rec_exc["original_brief"], str(new_brief.resolve()))


if __name__ == "__main__":
    unittest.main()
