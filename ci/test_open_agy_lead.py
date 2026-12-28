#!/usr/bin/env python3
"""Unit tests for content/skills/lead/scripts/open-agy-lead using a fake herdr binary."""
import importlib.machinery
import importlib.util
import io
import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "content" / "skills" / "lead" / "scripts" / "open-agy-lead"
SETTINGS = ROOT / "content" / "skills" / "lead" / "assets" / "agy-orchestrator.json"

FAKE_HERDR = r"""#!/usr/bin/env python3
import json, os, sys
from pathlib import Path

state_path = Path(os.environ["FAKE_HERDR_STATE"])
log_path = Path(os.environ["FAKE_HERDR_LOG"])
state = json.loads(state_path.read_text(encoding="utf-8"))
args = sys.argv[1:]

with log_path.open("a", encoding="utf-8") as fh:
    fh.write(json.dumps(args) + "\n")

def save():
    state_path.write_text(json.dumps(state), encoding="utf-8")

if args[:2] == ["tab", "list"]:
    print(json.dumps({"id": "cli:tab:list", "result": {"tabs": state.get("tabs", []), "type": "tab_list"}}))
elif args[:2] == ["pane", "list"]:
    panes = list(state.get("panes", []))
    if state.get("created_pane"):
        status = state.get("created_status", "idle")
        if state.get("phase") == "working":
            status = "working"
        panes.append({
            "pane_id": state["created_pane"],
            "tab_id": state["created_tab"],
            "agent": state.get("created_agent", "agy"),
            "agent_status": status,
            "name": state.get("created_name"),
            "terminal_title_stripped": state.get("created_name"),
        })
    print(json.dumps({"id": "cli:pane:list", "result": {"panes": panes, "type": "pane_list"}}))
elif args[:2] == ["tab", "create"]:
    cwd = args[args.index("--cwd") + 1]
    label = args[args.index("--label") + 1]
    state["created_pane"] = state.get("new_pane_id", "w93:p99")
    state["created_tab"] = state.get("new_tab_id", "w93:t99")
    state["created_name"] = label
    state["created_cwd"] = cwd
    save()
    print(json.dumps({
        "id": "cli:tab:create",
        "result": {
            "tab": {"tab_id": state["created_tab"], "label": label},
            "pane": {"pane_id": state["created_pane"], "tab_id": state["created_tab"]},
            "type": "tab_created",
        },
    }))
elif args[:2] == ["pane", "run"]:
    state["ran"] = args[2:]
    if state.get("scenario") == "custom_trust":
        state["phase"] = "custom_trust"
    elif state.get("scenario") == "trust_prompt":
        state["phase"] = "trust"
    elif state.get("scenario") == "trust_prompt_wrong_dir":
        state["phase"] = "trust_wrong"
    elif state.get("scenario") == "no_trust_prompt":
        state["phase"] = "working"
    elif state.get("scenario") == "never_starts":
        state["phase"] = "shell"
    save()
    print(json.dumps({"id": "cli:pane:run", "result": {"ok": True}}))
elif args[:2] == ["pane", "read"]:
    pane_id = args[2]
    state["reads"] = state.get("reads", 0) + 1
    save()
    phase = state.get("phase", "shell")
    if phase == "custom_trust":
        print(state["custom_screen"])
    elif phase == "trust":
        print(f"Do you trust the contents of this project?\n  {state.get('trust_dir', state.get('created_cwd', ''))}\n> Yes, proceed")
    elif phase == "trust_wrong":
        print(
            f"root@host:{state.get('created_cwd', '/')}# agy-a --dangerously-skip-permissions\n"
            "Do you trust the contents of this project?\n  /some/other/dir\n> Yes, proceed"
        )
    elif phase == "working":
        print("Orchestrator · Gemini Neon · high\nWorking... reading order")
    else:
        print(f"root@host:{state.get('created_cwd', '/')}# ")
elif args[:2] == ["pane", "send-keys"]:
    pane_id = args[2]
    keys = args[3:]
    state.setdefault("sent_keys", []).append({"pane_id": pane_id, "keys": keys})
    if state.get("phase") in ("trust", "custom_trust") and keys == ["Enter"]:
        state["phase"] = "working"
    save()
    print(json.dumps({"id": "cli:pane:send-keys", "result": {"ok": True}}))
else:
    sys.stderr.write(f"unexpected fake herdr args: {args}\n")
    sys.exit(9)
"""


class OpenAgyLeadTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.t = Path(self.tmp.name)
        self.herdr = self.t / "fake-herdr"
        self.herdr.write_text(FAKE_HERDR, encoding="utf-8")
        self.herdr.chmod(self.herdr.stat().st_mode | stat.S_IXUSR)
        self.state_file = self.t / "state.json"
        self.log_file = self.t / "log.jsonl"
        self.log_file.write_text("", encoding="utf-8")
        self.meminfo = self.t / "meminfo"
        self.meminfo.write_text("MemTotal:        8130560 kB\nMemAvailable:    4000000 kB\n", encoding="utf-8")
        self.proj = self.t / "proj"
        self.proj.mkdir()
        self.order = self.t / "order.md"
        self.order.write_text("# Order\nTest order.\n", encoding="utf-8")

    def tearDown(self):
        self.tmp.cleanup()

    def write_state(self, obj):
        self.state_file.write_text(json.dumps(obj), encoding="utf-8")

    def read_log(self):
        lines = [ln for ln in self.log_file.read_text(encoding="utf-8").splitlines() if ln.strip()]
        return [json.loads(ln) for ln in lines]

    def load_script(self):
        self.assertTrue(SCRIPT.is_file(), f"missing script: {SCRIPT}")
        loader = importlib.machinery.SourceFileLoader("open_agy_lead_under_test", str(SCRIPT))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)
        return mod

    def run_cmd(self, name="orch-test", extra_args=(), env_extra=None, avail_mb=3906, disk_mb=20000):
        env = dict(os.environ)
        env["HERDR_ENV"] = "1"
        env["OPEN_AGY_LEAD_SETTINGS"] = str(SETTINGS)
        env["FAKE_HERDR_STATE"] = str(self.state_file)
        env["FAKE_HERDR_LOG"] = str(self.log_file)
        env.pop("OPEN_AGY_LEAD_MEMINFO", None)
        env.pop("OPEN_AGY_LEAD_DISK_MB", None)
        env.pop("OPEN_AGY_LEAD_HERDR", None)
        if env_extra:
            env.update(env_extra)
        mod = self.load_script()
        buf = io.StringIO()
        argv = [name, str(self.proj), str(self.order), *extra_args]
        with mock.patch.dict(os.environ, env, clear=True), \
             mock.patch.object(mod, "read_available_mb", return_value=avail_mb), \
             mock.patch.object(mod, "read_free_disk_mb", return_value=disk_mb), \
             redirect_stdout(buf):
            if hasattr(mod, "HERDR_BIN"):
                with mock.patch.object(mod, "HERDR_BIN", str(self.herdr)):
                    try:
                        mod.main(argv)
                        rc = 0
                    except SystemExit as exc:
                        rc = exc.code if isinstance(exc.code, int) else 1
            else:
                os.environ["OPEN_AGY_LEAD_HERDR"] = str(self.herdr)
                try:
                    mod.main(argv)
                    rc = 0
                except SystemExit as exc:
                    rc = exc.code if isinstance(exc.code, int) else 1
        return subprocess.CompletedProcess([str(SCRIPT), *argv], rc, buf.getvalue(), "")

    def test_settings_asset_has_neon_and_helium(self):
        self.assertTrue(SETTINGS.is_file(), f"missing settings asset: {SETTINGS}")
        data = json.loads(SETTINGS.read_text(encoding="utf-8"))
        self.assertEqual(
            data,
            {"orchestrator": {"planner": "gemini-4-neon-high", "executor": "gemini-helium-high"}},
        )

    def test_trust_prompt_answers_only_created_pane_and_waits_for_working(self):
        self.write_state({
            "scenario": "trust_prompt",
            "new_pane_id": "w93:p42",
            "new_tab_id": "w93:t42",
            "trust_dir": str(self.proj),
            "tabs": [{"tab_id": "w93:t5", "label": "brain-3"}],
            "panes": [{"pane_id": "w93:p5", "agent": "claude", "agent_status": "working", "name": "brain-3"}],
        })
        res = self.run_cmd("orch-alpha", extra_args=["--timeout", "2", "--poll", "0.02"])
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        out = json.loads(res.stdout)
        self.assertEqual(out["status"], "working")
        self.assertEqual(out["pane_id"], "w93:p42")
        self.assertTrue(out["trust_answered"])
        self.assertEqual(out["planner"], "gemini-4-neon-high")
        self.assertEqual(out["executor"], "gemini-helium-high")

        calls = self.read_log()
        send_calls = [c for c in calls if c[:2] == ["pane", "send-keys"]]
        self.assertEqual(send_calls, [["pane", "send-keys", "w93:p42", "Enter"]])
        run_calls = [c for c in calls if c[:2] == ["pane", "run"]]
        self.assertEqual(len(run_calls), 1)
        self.assertEqual(run_calls[0][2], "w93:p42")
        launched = " ".join(run_calls[0][3:])
        self.assertIn("agy-a --dangerously-skip-permissions --settings", launched)
        self.assertIn(str(SETTINGS), launched)
        self.assertIn("--model gemini-pro-orchestrator-neon", launched)
        self.assertIn("/root/.agents/skills/lead/references/agy-lead.md", launched)
        self.assertNotIn("ws-opus56-brain", launched)

    def test_trust_prompt_wrong_directory_refused_without_enter(self):
        self.write_state({
            "scenario": "trust_prompt_wrong_dir",
            "new_pane_id": "w93:p43",
            "new_tab_id": "w93:t43",
            "tabs": [],
            "panes": [],
        })
        res = self.run_cmd("orch-beta", extra_args=["--timeout", "1", "--poll", "0.02"])
        self.assertEqual(res.returncode, 2, res.stdout + res.stderr)
        out = json.loads(res.stdout)
        self.assertEqual(out["code"], "trust_directory_mismatch")
        calls = self.read_log()
        self.assertEqual([c for c in calls if c[:2] == ["pane", "send-keys"]], [])

    def test_no_trust_prompt_skips_send_keys_and_reports_working(self):
        self.write_state({
            "scenario": "no_trust_prompt",
            "new_pane_id": "w93:p44",
            "new_tab_id": "w93:t44",
            "tabs": [],
            "panes": [],
        })
        res = self.run_cmd("orch-gamma", extra_args=["--timeout", "2", "--poll", "0.02"])
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        out = json.loads(res.stdout)
        self.assertEqual(out["status"], "working")
        self.assertFalse(out["trust_answered"])
        calls = self.read_log()
        self.assertEqual([c for c in calls if c[:2] == ["pane", "send-keys"]], [])

    def test_never_starts_exits_nonzero_and_never_says_working(self):
        self.write_state({
            "scenario": "never_starts",
            "new_pane_id": "w93:p45",
            "new_tab_id": "w93:t45",
            "tabs": [],
            "panes": [],
        })
        res = self.run_cmd("orch-delta", extra_args=["--timeout", "0.4", "--poll", "0.05"])
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        out = json.loads(res.stdout)
        self.assertEqual(out["status"], "failed")
        self.assertEqual(out["code"], "never_started")
        self.assertNotEqual(out.get("status"), "working")

    def test_refuses_memory_below_1500_mb_with_number_read(self):
        self.write_state({"tabs": [], "panes": []})
        res = self.run_cmd("orch-mem", avail_mb=1367)
        self.assertEqual(res.returncode, 2, res.stdout + res.stderr)
        out = json.loads(res.stdout)
        self.assertEqual(out["code"], "memory_low")
        self.assertEqual(out["available_mb"], 1367)
        self.assertIn("1367", out["detail"])
        self.assertEqual([c for c in self.read_log() if c[:2] == ["tab", "create"]], [])

    def test_refuses_disk_below_12000_mb_with_number_read(self):
        self.write_state({"tabs": [], "panes": []})
        res = self.run_cmd("orch-disk", disk_mb=11500)
        self.assertEqual(res.returncode, 2, res.stdout + res.stderr)
        out = json.loads(res.stdout)
        self.assertEqual(out["code"], "disk_low")
        self.assertEqual(out["free_disk_mb"], 11500)
        self.assertIn("11500", out["detail"])
        self.assertEqual([c for c in self.read_log() if c[:2] == ["tab", "create"]], [])

    def test_env_overrides_are_removed(self):
        src = SCRIPT.read_text(encoding="utf-8")
        self.assertNotIn("OPEN_AGY_LEAD_DISK_MB", src)
        self.assertNotIn("OPEN_AGY_LEAD_MEMINFO", src)
        self.assertNotIn("OPEN_AGY_LEAD_HERDR", src)

    def test_trust_tilde_without_absolute_path_refused(self):
        self.write_state({
            "scenario": "custom_trust",
            "custom_screen": "Do you trust the contents of this project?\n  ~\n> Yes, proceed",
            "new_pane_id": "w93:p50",
            "new_tab_id": "w93:t50",
            "tabs": [],
            "panes": [],
        })
        res = self.run_cmd("orch-tilde", extra_args=["--timeout", "0.3", "--poll", "0.02"])
        self.assertEqual(res.returncode, 2, res.stdout + res.stderr)
        self.assertEqual(json.loads(res.stdout)["code"], "trust_directory_mismatch")
        self.assertEqual([c for c in self.read_log() if c[:2] == ["pane", "send-keys"]], [])

    def test_trust_other_dir_above_question_refused(self):
        self.write_state({
            "scenario": "custom_trust",
            "custom_screen": "/some/other/dir\nDo you trust the contents of this project?\n> Yes",
            "new_pane_id": "w93:p51",
            "new_tab_id": "w93:t51",
            "tabs": [],
            "panes": [],
        })
        res = self.run_cmd("orch-above", extra_args=["--timeout", "0.3", "--poll", "0.02"])
        self.assertEqual(res.returncode, 2, res.stdout + res.stderr)
        self.assertEqual(json.loads(res.stdout)["code"], "trust_directory_mismatch")
        self.assertEqual([c for c in self.read_log() if c[:2] == ["pane", "send-keys"]], [])

    def test_trust_path_with_trailing_space_suffix_refused(self):
        self.write_state({
            "scenario": "custom_trust",
            "custom_screen": f"Do you trust the contents of this project?\n  {self.proj} copy\n> Yes",
            "new_pane_id": "w93:p52",
            "new_tab_id": "w93:t52",
            "tabs": [],
            "panes": [],
        })
        res = self.run_cmd("orch-space", extra_args=["--timeout", "0.3", "--poll", "0.02"])
        self.assertEqual(res.returncode, 2, res.stdout + res.stderr)
        self.assertEqual(json.loads(res.stdout)["code"], "trust_directory_mismatch")
        self.assertEqual([c for c in self.read_log() if c[:2] == ["pane", "send-keys"]], [])

    def test_trust_option_line_matching_trust_re_still_accepts_real_dir(self):
        self.write_state({
            "scenario": "custom_trust",
            "custom_screen": f"Do you trust the contents of this project?\n  {self.proj}\n> Yes, I trust this folder",
            "new_pane_id": "w93:p53",
            "new_tab_id": "w93:t53",
            "tabs": [],
            "panes": [],
        })
        res = self.run_cmd("orch-opt", extra_args=["--timeout", "1", "--poll", "0.02"])
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        out = json.loads(res.stdout)
        self.assertEqual(out["status"], "working")
        self.assertTrue(out["trust_answered"])
        self.assertEqual(
            [c for c in self.read_log() if c[:2] == ["pane", "send-keys"]],
            [["pane", "send-keys", "w93:p53", "Enter"]],
        )

    def test_refuses_when_four_agy_leads_running(self):
        self.write_state({
            "tabs": [{"tab_id": f"w93:t{i}", "label": f"orch-{i}"} for i in range(4)],
            "panes": [
                {"pane_id": f"w93:p{i}", "agent": "agy", "agent_status": "working", "name": f"orch-{i}"}
                for i in range(4)
            ],
        })
        res = self.run_cmd("orch-five")
        self.assertEqual(res.returncode, 2, res.stdout + res.stderr)
        out = json.loads(res.stdout)
        self.assertEqual(out["code"], "agy_lead_limit")
        self.assertEqual(out["running"], 4)
        self.assertIn("4", out["detail"])
        self.assertEqual([c for c in self.read_log() if c[:2] == ["tab", "create"]], [])

    def test_refuses_duplicate_name_in_tab_or_pane(self):
        for case, state in (
            ("tab_label", {"tabs": [{"tab_id": "w93:t1", "label": "orch-dup"}], "panes": []}),
            ("pane_name", {"tabs": [], "panes": [{"pane_id": "w93:p1", "agent": "agy", "name": "orch-dup"}]}),
        ):
            with self.subTest(case=case):
                self.log_file.write_text("", encoding="utf-8")
                self.write_state(state)
                res = self.run_cmd("orch-dup")
                self.assertEqual(res.returncode, 2, res.stdout + res.stderr)
                out = json.loads(res.stdout)
                self.assertEqual(out["code"], "duplicate_name")
                self.assertEqual([c for c in self.read_log() if c[:2] == ["tab", "create"]], [])


if __name__ == "__main__":
    unittest.main()
