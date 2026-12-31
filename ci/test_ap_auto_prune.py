#!/usr/bin/env python3
"""Tests for scripts/ap-auto-prune and deploy/ap-disk-auto-prune.{service,timer}."""
import contextlib
import fcntl
import importlib.machinery
import importlib.util
import io
import json
import os
import signal
import stat
import subprocess
import sys
import tempfile
import textwrap
import time
import unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
RUNNER = REPO / "scripts" / "ap-auto-prune"
DEPLOY = REPO / "deploy"
NOW_ISO = "2026-12-26T18:00:00Z"

FAKE_ARCHIVE = textwrap.dedent("""\
    #!/usr/bin/env python3
    import json, os, signal, sys, time
    state = os.environ["AP_ARCHIVE_STATE"]
    cfg = json.load(open(os.path.join(state, "fake_archive.json")))
    log_path = os.path.join(state, "log.jsonl")
    args = sys.argv[1:]
    with open(os.path.join(state, "archive_calls.jsonl"), "a") as f:
        f.write(json.dumps(args) + "\\n")

    def read_log():
        out = {}
        if os.path.exists(log_path):
            for line in open(log_path):
                o = json.loads(line)
                out[o["id"]] = o
        return out

    def append_log(rec):
        with open(log_path, "a") as f:
            f.write(json.dumps(rec) + "\\n")

    def save_cfg():
        json.dump(cfg, open(os.path.join(state, "fake_archive.json"), "w"))

    def err(rc, code):
        sys.stderr.write(json.dumps({"error": {"code": code}}) + "\\n")
        sys.exit(rc)

    def maybe_sleep(mapping, key):
        if key in mapping:
            def _h(sig, _):
                with open(os.path.join(state, "got_term"), "w") as f:
                    f.write(str(sig))
                sys.exit(143)
            signal.signal(signal.SIGTERM, _h)
            with open(os.path.join(state, "sleep_ready"), "w") as f:
                f.write(key)
            time.sleep(mapping[key])

    verb = args[0] if args else ""
    if verb == "plan" and len(args) == 2:
        cls = args[1]
        if cls in cfg.get("busy_classes", []): err(2, "busy")
        if cls in cfg.get("fail_plan", []): err(3, "plan_boom")
        q = cfg.get("uploads", {}).get(cls, [])
        print(json.dumps({"class": cls, "files": len(q), "bytes": q[0]["bytes"] if q else 0}))
    elif verb == "upload" and len(args) == 2:
        cls = args[1]
        if cls in cfg.get("busy_classes", []): err(2, "busy")
        if cls in cfg.get("fail_upload", []): err(3, "stream_failed")
        q = cfg.get("uploads", {}).get(cls, [])
        if not q:
            if cfg.get("nothing_exit2"): err(2, "nothing_to_archive")
            print(json.dumps({"state": "nothing_selected"}))
            sys.exit(0)
        rec = q.pop(0); save_cfg(); append_log(rec); print(json.dumps(rec))
    elif args[:2] == ["upload", "--verify"] and len(args) == 3:
        rid = args[2]
        if rid in cfg.get("fail_verify", []): err(3, "readback_mismatch")
        rec = dict(read_log()[rid], state="verified", remote_id="r-" + rid)
        append_log(rec); print(json.dumps(rec))
    elif verb == "prove" and len(args) == 2:
        rid = args[1]
        if rid in cfg.get("busy_prove", []): err(2, "busy")
        if rid in cfg.get("fail_prove", []): err(3, cfg.get("fail_prove_code", "restore_mismatch"))
        if rid in cfg.get("heal_prove", []):
            ont_p = os.path.join(state, "fake_ont.json")
            oc = json.load(open(ont_p))
            oc.get("gate_answers", {}).pop("ap-archive:agy-sessions:" + rid, None)
            json.dump(oc, open(ont_p, "w"))
        rec = dict(read_log()[rid], state="restorable")
        if cfg.get("promote_after_prove") == rid:
            ont_p = os.path.join(state, "fake_ont.json")
            oc = json.load(open(ont_p))
            for p in oc.get("policies", []): p["head"]["fields"]["mode"]["value"] = "enforce"
            json.dump(oc, open(ont_p, "w"))
        append_log(rec); print(json.dumps(rec))
    elif verb == "prune" and len(args) >= 2:
        rid = args[1]
        maybe_sleep(cfg.get("sleep_prune", {}), rid)
        if rid in cfg.get("busy_prune", []): err(2, "busy")
        if rid in cfg.get("stop_prune", {}): err(cfg["stop_prune"][rid], "stopped")
        if rid in cfg.get("policy_prune", {}): err(*cfg["policy_prune"][rid])
        if rid in cfg.get("refuse_prune", {}): err(*cfg["refuse_prune"][rid])
        if rid in cfg.get("fail_prune", []): err(3, "delete_failed")
        cur = read_log()[rid]
        pol_key = args[args.index("--policy") + 1] if "--policy" in args else ""
        if rid in cfg.get("fail_after_mark", {}):
            spec = cfg["fail_after_mark"][rid]
            append_log(dict(cur, prune_begun=pol_key))
            if spec.get("sleep"): time.sleep(spec["sleep"])
            if spec.get("sigkill"): os.kill(os.getpid(), signal.SIGKILL)
            if spec.get("no_err"): sys.exit(spec.get("rc", 1))
            err(spec.get("rc", 3), spec.get("code", "delete_failed"))
        if rid in cfg.get("fail_after_partial", {}):
            spec = cfg["fail_after_partial"][rid]
            append_log(dict(cur, state="restorable", bytes_freed=spec.get("bytes_freed", 0), prune_begun=pol_key))
            if spec.get("sleep"): time.sleep(spec["sleep"])
            if spec.get("sigkill"): os.kill(os.getpid(), signal.SIGKILL)
            if spec.get("no_err"): sys.exit(spec.get("rc", 1))
            err(spec.get("rc", 3), spec.get("code", "delete_failed"))
        if rid in cfg.get("timeout_no_mark", {}):
            time.sleep(cfg["timeout_no_mark"][rid]); sys.exit(3)
        if rid in cfg.get("cut_partial_prune", {}):
            cut_b, rem_b = cfg["cut_partial_prune"].pop(rid)
            prev = cur.get("bytes_freed") if type(cur.get("bytes_freed")) is int else 0
            rec = dict(cur, state="restorable", bytes_freed=prev + cut_b, prune_begun=cur.get("prune_begun") or pol_key)
            cfg.setdefault("prune_after_cut", {})[rid] = (prev + cut_b, rem_b)
            save_cfg(); append_log(rec); err(3, "stopped")
        elif rid in cfg.get("prune_after_cut", {}):
            prev_b, rem_b = cfg["prune_after_cut"].pop(rid); save_cfg()
            rec = dict(cur, state="closed", bytes_freed=prev_b + rem_b, prune_policy_id=pol_key)
        elif rid in cfg.get("fail_after_pruned", {}):
            spec = cfg["fail_after_pruned"][rid]
            if isinstance(spec, dict):
                rec = dict(cur, state="pruned", prune_policy_id=pol_key, bytes_freed=spec.get("bytes_freed", 0))
                append_log(rec)
                if spec.get("sleep"):
                    time.sleep(spec["sleep"])
                if spec.get("no_err"):
                    sys.exit(spec.get("rc", 1))
                err(spec.get("rc", 3), spec.get("code", "policy_apply_refused"))
            rec = dict(cur, state="pruned", prune_policy_id=pol_key, bytes_freed=spec)
            append_log(rec); err(3, "policy_apply_refused")
        elif rid in cfg.get("prune_stay_restorable_marked", []):
            rec = dict(cur, state="restorable", prune_begun=pol_key)
        elif rid in cfg.get("prune_stay_restorable", []):
            rec = dict(cur, state="restorable", bytes_freed=0)
        elif rid in cfg.get("prune_zero_freed", []):
            rec = dict(cur, state="pruned", bytes_freed=0, prune_policy_id=pol_key)
        elif rid in cfg.get("close_pruned", []):
            rec = dict(cur, state="closed")
        else:
            rec = dict(cur, state="closed", bytes_freed=cur.get("bytes", 0), prune_policy_id=pol_key)
        append_log(rec)
        if cfg.get("stop_after_prune") == rid:
            open(os.path.join(state, "STOP"), "w").close()
        if rid in cfg.get("clock_after_prune", {}):
            open(os.path.join(state, "fake_clock"), "w").write(cfg["clock_after_prune"][rid])
        if cfg.get("mutate_policy_after_prune") == rid:
            ont_p = os.path.join(state, "fake_ont.json")
            oc = json.load(open(ont_p))
            for p in oc.get("policies", []):
                if cfg.get("replace_policy_key"):
                    p["id"]["native_key"] = cfg["replace_policy_key"]
                else:
                    p["head"]["fields"]["status"]["value"] = "revoked"
            json.dump(oc, open(ont_p, "w"))
        print(json.dumps(rec))
    else:
        err(2, "usage")
""")

FAKE_ONT = textwrap.dedent("""\
    #!/usr/bin/env python3
    import json, os, sys
    state = os.environ["AP_ARCHIVE_STATE"]
    cfg = json.load(open(os.path.join(state, "fake_ont.json")))
    body = json.loads(sys.stdin.read() or "{}")
    args = sys.argv[1:]
    with open(os.path.join(state, "ont_calls.jsonl"), "a") as f:
        f.write(json.dumps({"args": args, "body": body}) + "\\n")
    if cfg.get("unreadable"):
        sys.stdout.write("not json"); sys.exit(0)
    if args == ["search"]:
        n_s = cfg.get("_search_calls", 0) + 1
        cfg["_search_calls"] = n_s
        fail_s = cfg.get("fail_search_once")
        if fail_s == n_s:
            cfg["fail_search_once"] = None
            json.dump(cfg, open(os.path.join(state, "fake_ont.json"), "w"))
            sys.stdout.write("not json"); sys.exit(0)
        objs = cfg.get("policies", []) if body.get("object_type") == "standing_prune_policy" else []
        print(json.dumps({"status": "ok", "result": {"objects": objs, "continuation": None}}))
        if cfg.get("stop_on_search") == n_s:
            open(os.path.join(state, "STOP"), "w").close()
        if cfg.get("clock_on_search") == n_s:
            open(os.path.join(state, "fake_clock"), "w").write(cfg["clock_on_search_iso"])
        if cfg.get("stop_on_search") or cfg.get("clock_on_search") or fail_s is not None:
            json.dump(cfg, open(os.path.join(state, "fake_ont.json"), "w"))
    elif args == ["fn", "sql_auto_prune_gate_ok"]:
        if cfg.get("gate_error"):
            print(json.dumps({"error": {"code": cfg["gate_error"]}})); sys.exit(2)
        wt = body["parameters"]["archive_word_target"]
        pk = body["parameters"]["policy_key"]
        pol = next((p for p in cfg.get("policies", []) if (p.get("id") or {}).get("native_key") == pk), None)
        mode = (((pol or {}).get("head") or {}).get("fields") or {}).get("mode", {}).get("value")
        fb = "ok" if mode == "enforce" else "policy_not_enforced"
        ans = cfg.get("gate_answers", {}).get(wt, cfg.get("default_gate", fb))
        if ans == "__missing__":
            print(json.dumps({"domain": "work", "function": "sql_auto_prune_gate_ok"}))
        else:
            print(json.dumps({"answer": ans, "domain": "work", "function": "sql_auto_prune_gate_ok"}))
        if cfg.get("add_policy_on_gate"):
            cfg.setdefault("policies", []).append(cfg.pop("add_policy_on_gate"))
            json.dump(cfg, open(os.path.join(state, "fake_ont.json"), "w"))
    elif args[:2] == ["action", "apply"]:
        if cfg.get("record_pass_unreadable"):
            sys.stdout.write("not json"); sys.exit(0)
        if cfg.get("record_pass_error"):
            print(json.dumps({"error": {"code": cfg["record_pass_error"]}})); sys.exit(2)
        if cfg.get("record_pass_refused"):
            print(json.dumps({"status": "refused", "code": cfg["record_pass_refused"]})); sys.exit(2)
        outcome = cfg.get("record_pass_outcome", "applied")
        print(json.dumps({"status": "ok", "result": {"outcome": outcome, "request_id": body.get("request_id")}}))
    else:
        print(json.dumps({"status": "refused", "code": "unknown_cmd"})); sys.exit(2)
""")


def make_policy(key="pol-v3-1", mode="dry_run", status="active", profile="v3_host_restore",
                expires_at="2027-02-20T00:00:00Z", classes=None):
    v = lambda val: {"kind": "value", "value": val}
    if classes is None:
        classes = ["agy-sessions"]
    return {
        "id": {"namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": key, "object_type": "standing_prune_policy"},
        "head": {"fields": {"status": v(status), "mode": v(mode), "verification_profile": v(profile), "expires_at": v(expires_at), "classes": v(classes)}},
    }


def make_rec(rid, cls="agy-sessions", state="verified", size=100_000_000, cutoff="2026-12-24T00:00:00Z", **extra):
    return {"id": rid, "class": cls, "state": state, "bytes": size, "sessions": 1, "files": 1, "cutoff": cutoff, **extra}


def load_runner():
    loader = importlib.machinery.SourceFileLoader("ap_auto_prune_mod", str(RUNNER))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class ApAutoPruneTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.state = Path(self.tmp.name) / "state"
        self.state.mkdir(mode=0o700)
        self.cfg_path = Path(self.tmp.name) / "backup.json"
        self.cfg_path.write_text(json.dumps({"remote": "gdrive-lifecycle:test"}), encoding="utf-8")
        self.fake_arch, self.fake_ont = Path(self.tmp.name) / "fake-archive", Path(self.tmp.name) / "fake-ont"
        for p, body in ((self.fake_arch, FAKE_ARCHIVE), (self.fake_ont, FAKE_ONT)):
            p.write_text(body, encoding="utf-8"); p.chmod(0o755)
        self.set_archive_cfg({})
        self.set_ont_cfg({"policies": [make_policy()]})

    def tearDown(self): self.tmp.cleanup()
    def set_archive_cfg(self, data): (self.state / "fake_archive.json").write_text(json.dumps(data), encoding="utf-8")
    def set_ont_cfg(self, data): (self.state / "fake_ont.json").write_text(json.dumps(data), encoding="utf-8")
    def seed_log(self, recs): (self.state / "log.jsonl").write_text("".join(json.dumps(r) + "\n" for r in recs), encoding="utf-8")

    def clear_logs(self):
        for name in ("archive_calls.jsonl", "ont_calls.jsonl", "auto-prune-last.json"):
            (self.state / name).unlink(missing_ok=True)

    def archive_calls(self):
        p = self.state / "archive_calls.jsonl"
        return [json.loads(l) for l in p.read_text().splitlines()] if p.exists() else []

    def ont_calls(self):
        p = self.state / "ont_calls.jsonl"
        return [json.loads(l) for l in p.read_text().splitlines()] if p.exists() else []

    def passes(self):
        return [c["body"] for c in self.ont_calls() if c["args"][:2] == ["action", "apply"]]

    def run_runner(self, free_bytes=10_000_000_000, now_iso=NOW_ISO, extra=(), expect_rc=0):
        env = dict(os.environ, AP_ARCHIVE_STATE=str(self.state), AP_BACKUP_CONFIG=str(self.cfg_path),
                   AP_ARCHIVE_NOW=now_iso, AP_AUTO_PRUNE_CPU_SAMPLE_SECONDS="0")
        cmd = [sys.executable, "-I", "-B", str(RUNNER), "--state", str(self.state), "--config", str(self.cfg_path),
               "--ap-archive", str(self.fake_arch), "--ont", str(self.fake_ont),
               "--free-bytes", str(free_bytes), "--load-wait", "0.2", "--load-poll", "0.05", *extra]
        res = subprocess.run(cmd, env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=15)
        self.assertEqual(res.returncode, expect_rc, f"stderr={res.stderr} stdout={res.stdout}")
        return json.loads(res.stdout.strip().splitlines()[-1])

    # spec: specs/ap/archive.md#R65
    def test_lock_busy_writes_nothing_and_free_lock_runs(self):
        fd = os.open(self.state / "auto-prune.lock", os.O_CREAT | os.O_RDWR, 0o600)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            out = self.run_runner()
            self.assertEqual(out["status"], "busy")
            self.assertFalse((self.state / "auto-prune-last.json").exists())
            self.assertEqual(self.ont_calls(), [])
        finally:
            os.close(fd)
        out2 = self.run_runner()
        self.assertEqual(out2["status"], "ok")
        self.assertTrue((self.state / "auto-prune-last.json").exists())

    # spec: specs/ap/archive.md#R65
    def test_lesson_hours_edges_every_day(self):
        self.seed_log([make_rec("g1", state="restorable")])
        for day in ("2026-12-26", "2026-12-28", "2026-12-31"):  # Saturday, Monday, Thursday
            for clock, quiet in (("03:59:59Z", False), ("04:00:00Z", True),
                                 ("12:59:59Z", True), ("13:00:00Z", False)):
                ts = f"{day}T{clock}"
                with self.subTest(ts=ts):
                    self.clear_logs()
                    out = self.run_runner(now_iso=ts)
                    if quiet:
                        self.assertEqual((out["status"], out["reason"]), ("ok", "lesson_hours"))
                        self.assertEqual(self.archive_calls(), [])
                        self.assertFalse(any(c["args"] == ["search"] for c in self.ont_calls()))
                    else:
                        self.assertNotEqual(out["reason"], "lesson_hours")
                        self.assertTrue(len(self.archive_calls()) > 0)

    # spec: specs/ap/archive.md#R65
    def test_stop_file_stops_before_reading_anything(self):
        self.seed_log([make_rec("g1", state="restorable")])
        (self.state / "STOP").write_text("", encoding="utf-8")
        out = self.run_runner()
        self.assertEqual((out["status"], out["reason"]), ("ok", "stopped"))
        self.assertIsNone(out["free_before"])
        self.assertEqual(self.archive_calls(), [])
        self.assertFalse(any(c["args"] == ["search"] for c in self.ont_calls()))
        self.assertEqual(stat.S_IMODE((self.state / "auto-prune-last.json").stat().st_mode), 0o600)

    # spec: specs/ap/archive.md#R65
    def test_classes_and_policy_class_allowlist(self):
        mod = load_runner()
        self.assertEqual(mod.CLASSES, ("agy-sessions",))
        self.seed_log([make_rec("e1", cls="evals-gt7d", state="restorable"),
                       make_rec("t1", cls="task-dirs", state="restorable"),
                       make_rec("g1", cls="agy-sessions", state="restorable")])
        self.set_ont_cfg({"policies": [make_policy(mode="enforce", classes=["evals-gt7d"])]})
        self.set_archive_cfg({"uploads": {"agy-sessions": [make_rec("g2", state="verified")]}})
        out = self.run_runner()
        self.assertEqual(list(out["classes"].keys()), ["agy-sessions"])
        self.assertEqual(out["classes"]["agy-sessions"]["proved"], 1)
        self.assertFalse(any(c[0] == "prune" for c in self.archive_calls()))
        # Opposite: policy names agy-sessions -> prunes both restorable records
        self.clear_logs()
        self.seed_log([make_rec("g1", state="restorable", prune_policy_id="pol-v3-1"),
                       make_rec("g2", state="restorable")])
        self.set_ont_cfg({"policies": [make_policy(mode="enforce", classes=["agy-sessions"])]})
        out2 = self.run_runner()
        self.assertEqual(out2["classes"]["agy-sessions"]["pruned"], 2)

    # spec: specs/ap/archive.md#R65
    def test_policy_selection_and_no_policy_still_uploads_and_proves(self):
        legacy = {"id": {"object_type": "standing_prune_policy", "native_key": "leg"},
                  "head": {"properties": {"status": "active", "verification_profile": "v3_host_restore", "expires_at": "2027-02-20T00:00:00Z"}}}
        cases = (
            ("none", {"policies": []}, 0),
            ("two", {"policies": [make_policy("p1"), make_policy("p2")]}, 0),
            ("expired", {"policies": [make_policy(expires_at="2026-12-01T00:00:00Z")]}, 0),
            ("wrong_profile", {"policies": [make_policy(profile="v2_pc_decrypt_attest")]}, 0),
            ("legacy_head", {"policies": [legacy]}, 0),
            ("unreadable", {"unreadable": True}, 1),
        )
        for name, ont_cfg, rc in cases:
            with self.subTest(case=name):
                self.clear_logs(); self.set_ont_cfg(ont_cfg)
                self.seed_log([make_rec("g1", state="restorable")])
                self.set_archive_cfg({"uploads": {"agy-sessions": [make_rec("g2", state="verified")]}})
                out = self.run_runner(expect_rc=rc)
                self.assertEqual(out["reason"], "no_policy")
                self.assertIsNone(out["policy"])
                self.assertFalse(any(c[0] == "prune" for c in self.archive_calls()))
                self.assertIn(["prove", "g2"], self.archive_calls())
        # Opposite: single active unexpired v3 policy is chosen
        self.clear_logs(); self.set_ont_cfg({"policies": [make_policy(key="ok-pol", mode="dry_run")]})
        out_ok = self.run_runner()
        self.assertEqual(out_ok["policy"]["key"], "ok-pol")

    # spec: specs/ap/archive.md#R65
    def test_open_records_first_resume_pruned_and_plan_loop(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([
            make_rec("u1", state="uploaded", size=10),
            make_rec("v1", state="verified", size=20),
            make_rec("r1", state="restorable", size=100),
            make_rec("p1", state="pruned", size=200, bytes_freed=50, prune_policy_id="pol-v3-1"),
            make_rec("pm", state="pruned", size=400, bytes_freed=400),
        ])
        self.set_archive_cfg({"nothing_exit2": True, "uploads": {"agy-sessions": [make_rec("n1", state="verified", size=300)]}})
        out = self.run_runner()
        calls = self.archive_calls()
        pruned_ids = [c[1] for c in calls if c[0] == "prune"]
        self.assertEqual((out["classes"]["agy-sessions"]["verified"], out["classes"]["agy-sessions"]["proved"]), (1, 3))
        self.assertEqual((out["classes"]["agy-sessions"]["uploaded"], out["classes"]["agy-sessions"]["pruned"]), (1, 5))
        self.assertEqual(out["freed_bytes"], 580)
        self.assertLess(calls.index(["upload", "--verify", "u1"]), calls.index(["plan", "agy-sessions"]))
        self.assertIn("p1", pruned_ids)
        self.assertNotIn("pm", pruned_ids)
        self.assertFalse((self.state / "cards.jsonl").exists())

    # spec: specs/ap/archive.md#R65
    def test_restorable_after_prune_exit_zero_not_retaken(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([make_rec("old", state="pruned", prune_policy_id="pol-v3-1", bytes_freed=0),
                       make_rec("k1", state="restorable", size=100)])
        self.set_archive_cfg({"prune_stay_restorable": ["k1"], "uploads": {"agy-sessions": [make_rec("k1", state="restorable", size=100)]}})
        self.run_runner()
        self.assertEqual(len([c for c in self.archive_calls() if c[:2] == ["prune", "k1"]]), 1)

    # spec: specs/ap/archive.md#R65
    def test_dry_run_gate_answers_and_error(self):
        self.seed_log([make_rec("a1", state="restorable", size=10),
                       make_rec("a2", state="restorable", size=20),
                       make_rec("a3", state="restorable", size=30)])
        self.set_ont_cfg({"policies": [make_policy(mode="dry_run")], "gate_answers": {
            "ap-archive:agy-sessions:a1": "ok",
            "ap-archive:agy-sessions:a2": "policy_not_enforced",
            "ap-archive:agy-sessions:a3": "cap_exceeded",
        }})
        out = self.run_runner()
        self.assertFalse(any(c[0] == "prune" for c in self.archive_calls()))
        self.assertEqual((out["classes"]["agy-sessions"]["dry_run_eligible"], out["classes"]["agy-sessions"]["gate_blocked"]), (2, 1))
        m = self.passes()[-1]["parameters"]["members"][0]
        self.assertEqual((m["member"], m["reason_code"]), ("pol-v3-1", "dry_run_eligible"))
        # Gate error fails the class
        self.clear_logs()
        self.set_ont_cfg({"policies": [make_policy(mode="dry_run")], "gate_error": "not_granted"})
        out2 = self.run_runner()
        self.assertEqual(out2["classes"]["agy-sessions"]["error"], "gate_unreadable")

    # spec: specs/ap/archive.md#R65
    def test_first_enforced_pass_limits_to_one_then_allows_multiple(self):
        self.set_ont_cfg({"policies": [make_policy(key="pol-new", mode="enforce")]})
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-other"),
                       make_rec("g1", state="restorable", size=100),
                       make_rec("g2", state="restorable", size=200),
                       make_rec("g3", state="restorable", size=300)])
        out1 = self.run_runner()
        self.assertEqual((out1["classes"]["agy-sessions"]["pruned"], out1["freed_bytes"]), (1, 100))
        self.clear_logs()
        out2 = self.run_runner()
        pruned2 = [c[1] for c in self.archive_calls() if c[0] == "prune"]
        self.assertEqual(set(pruned2), {"g2", "g3"})
        self.assertEqual(out2["freed_bytes"], 500)

    # spec: specs/ap/archive.md#R65
    def test_stop_and_policy_change_between_two_archives(self):
        base = [make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                make_rec("g1", state="restorable", size=100), make_rec("g2", state="restorable", size=100)]
        self.seed_log(base); self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.set_archive_cfg({"stop_after_prune": "g1"})
        out = self.run_runner()
        self.assertEqual((out["status"], out["reason"]), ("ok", "stopped"))
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["g1"])
        (self.state / "STOP").unlink(); self.clear_logs(); self.seed_log(base)
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.set_archive_cfg({"mutate_policy_after_prune": "g1"})
        self.run_runner()
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["g1"])
        self.clear_logs(); self.seed_log(base)
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.set_archive_cfg({"mutate_policy_after_prune": "g1", "replace_policy_key": "pol-v3-2"})
        out3 = self.run_runner()
        self.assertEqual((out3["status"], out3["reason"]), ("ok", "policy_changed"))
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["g1"])

    # spec: specs/ap/archive.md#R65
    def test_policy_promoted_during_a_pass_ends_it_and_the_next_pass_is_the_first(self):
        self.set_ont_cfg({"policies": [make_policy(mode="dry_run")]})
        self.seed_log([make_rec("g1", state="restorable", size=10), make_rec("g2", state="restorable", size=10),
                       make_rec("g3", state="verified", size=10)])
        self.set_archive_cfg({"promote_after_prove": "g3"})
        out = self.run_runner()
        self.assertEqual((out["status"], out["reason"], out["policy"]["mode"]), ("ok", "policy_changed", "dry_run"))
        self.assertEqual([c for c in self.archive_calls() if c[0] == "prune"], [])
        out = self.run_runner()
        self.assertEqual((out["policy"]["mode"], out["classes"]["agy-sessions"]["pruned"]), ("enforce", 1))
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["g1"])

    # spec: specs/ap/archive.md#R65
    def test_sigterm_during_prune_forwards_to_child(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([make_rec("g1", state="restorable", size=100)])
        self.set_archive_cfg({"sleep_prune": {"g1": 10}})
        env = dict(os.environ, AP_ARCHIVE_STATE=str(self.state), AP_BACKUP_CONFIG=str(self.cfg_path),
                   AP_ARCHIVE_NOW=NOW_ISO, AP_AUTO_PRUNE_CPU_SAMPLE_SECONDS="0")
        proc = subprocess.Popen(
            [sys.executable, "-I", "-B", str(RUNNER), "--state", str(self.state), "--config", str(self.cfg_path),
             "--ap-archive", str(self.fake_arch), "--ont", str(self.fake_ont), "--free-bytes", "10000000000",
             "--load-wait", "0.2", "--load-poll", "0.05", "--term-grace", "2"],
            env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        ready_file = self.state / "sleep_ready"
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline and not ready_file.exists():
            time.sleep(0.05)
        self.assertTrue(ready_file.exists())
        proc.send_signal(signal.SIGTERM)
        proc.communicate(timeout=5)
        self.assertTrue((self.state / "got_term").exists())

    # spec: specs/ap/archive.md#R65
    def test_host_room_cpu_and_memory_gate(self):
        mod = load_runner()
        fd = mod.open_state_dir(str(self.state))
        try:
            seq = iter([(200, 100), (300, 160), (200, 100), (300, 198), (300, 198), (400, 296)])
            with mock.patch.dict(os.environ, {"AP_ARCHIVE_NOW": NOW_ISO}):
                with mock.patch.object(mod, "CPU_SAMPLE_SECONDS", 0.0), \
                     mock.patch.object(mod, "mem_available_bytes", return_value=4_000_000_000), \
                     mock.patch.object(mod, "read_proc_stat", side_effect=lambda _p: next(seq)):
                    self.assertEqual(mod.wait_for_host_room(0.05, 0.01, fd), "ok")
                    self.assertEqual(mod.wait_for_host_room(0.05, 0.01, fd), "host_busy")
                with mock.patch.object(mod, "mem_available_bytes", return_value=100_000_000):
                    self.assertEqual(mod.wait_for_host_room(0.05, 0.01, fd), "host_busy")
        finally:
            os.close(fd)

    # spec: specs/ap/archive.md#R65
    def test_prune_stopped_policy_codes_and_cut_freed_bytes(self):
        for cfg_key, val, want_reason in (
            ("stop_prune", 2, "stopped"), ("stop_prune", 3, "stopped"),
            ("policy_prune", [2, "policy_revoked"], "policy_changed"),
            ("policy_prune", [3, "policy_expired"], "policy_changed"),
        ):
            with self.subTest(cfg_key=cfg_key, val=val):
                self.clear_logs(); self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
                self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"), make_rec("p1", state="restorable")])
                self.set_archive_cfg({cfg_key: {"p1": val}})
                out = self.run_runner()
                self.assertEqual((out["status"], out["reason"]), ("ok", want_reason))
                self.assertFalse(any(m["member"].startswith("class:") for m in self.passes()[-1]["parameters"]["members"]))
        # Cut prune counts partial bytes_freed in pass 1 and delta in pass 2; ignores damaged cards.jsonl
        (self.state / "cards.jsonl").write_text("{damaged\n", encoding="utf-8")
        self.clear_logs(); self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                       make_rec("cut1", state="restorable", size=2_000_000_000),
                       make_rec("cut2", state="restorable", size=1_000_000_000)])
        self.set_archive_cfg({"cut_partial_prune": {"cut1": [1_500_000_000, 500_000_000]}})
        out1 = self.run_runner()
        self.assertEqual((out1["reason"], out1["freed_bytes"]), ("stopped", 1_500_000_000))
        out2 = self.run_runner()
        self.assertEqual((out2["status"], out2["freed_bytes"]), ("ok", 1_500_000_000))
        # fail_after_pruned also counts its freed bytes
        self.clear_logs(); self.seed_log([make_rec("cut3", state="restorable", size=900)])
        self.set_archive_cfg({"fail_after_pruned": {"cut3": 700}})
        out3 = self.run_runner()
        self.assertEqual((out3["status"], out3["reason"], out3["freed_bytes"]), ("degraded", "nothing_to_do", 700))

    # spec: specs/ap/archive.md#R65
    def test_busy_skips_class_and_error_records_failed_member(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.set_archive_cfg({"busy_classes": ["agy-sessions"]})
        out = self.run_runner()
        self.assertEqual(out["status"], "ok")
        self.assertTrue(out["classes"]["agy-sessions"]["skipped_busy"])
        self.assertFalse(any(m["member"].startswith("class:") for m in self.passes()[-1]["parameters"]["members"]))
        # Non-busy error ends class, records failed member, and pg-dumps-old still runs
        self.clear_logs()
        self.seed_log([make_rec("dump-1", cls="pg-dumps-old", state="verified")])
        self.set_archive_cfg({"fail_plan": ["agy-sessions"]})
        out2 = self.run_runner()
        self.assertEqual(out2["status"], "degraded")
        self.assertEqual(out2["classes"]["agy-sessions"]["error"], "plan_boom")
        self.assertEqual(out2["classes"]["pg-dumps-old"]["proved"], 1)
        members = self.passes()[-1]["parameters"]["members"]
        self.assertTrue(any(m["member"] == "class:agy-sessions" and m["member_result"] == "failed" for m in members))

    # spec: specs/ap/archive.md#R65
    def test_pg_dumps_verify_all_and_prove_newest_one(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([
            make_rec("d-up", cls="pg-dumps-old", state="uploaded", cutoff="2026-12-22T00:00:00Z"),
            make_rec("d-old", cls="pg-dumps-old", state="verified", cutoff="2026-12-23T00:00:00Z"),
            make_rec("d-new", cls="pg-dumps-old", state="verified", cutoff="2026-12-24T00:00:00Z"),
            make_rec("d-rest", cls="pg-dumps-old", state="restorable"),
            make_rec("d-closed", cls="pg-dumps-old", state="closed"),
        ])
        out1 = self.run_runner()
        calls1 = [c for c in self.archive_calls() if any(x.startswith("d-") for x in c)]
        self.assertEqual(calls1, [["upload", "--verify", "d-up"], ["prove", "d-new"]])
        self.assertEqual((out1["classes"]["pg-dumps-old"]["verified"], out1["classes"]["pg-dumps-old"]["proved"]), (1, 1))
        self.assertFalse(any(c[0] == "prune" for c in self.archive_calls()))
        # Busy on prove skips without failing; error on prove records failed member
        self.clear_logs(); self.set_archive_cfg({"busy_prove": ["d-old"]})
        out_busy = self.run_runner()
        self.assertEqual(out_busy["status"], "ok")
        self.assertTrue(out_busy["classes"]["pg-dumps-old"]["skipped_busy"])
        self.clear_logs(); self.set_archive_cfg({"fail_prove": ["d-old"]})
        out_err = self.run_runner()
        self.assertEqual(out_err["classes"]["pg-dumps-old"]["error"], "restore_mismatch")
        self.assertTrue(any(m["member"] == "class:pg-dumps-old" and m["member_result"] == "failed" for m in self.passes()[-1]["parameters"]["members"]))

    # spec: specs/ap/archive.md#R65
    def test_record_pass_contract_and_systemd_units(self):
        for cfg in ({"record_pass_refused": "not_granted"}, {"record_pass_error": "boom"}, {"record_pass_unreadable": True}):
            with self.subTest(cfg=cfg):
                self.set_ont_cfg(dict({"policies": [make_policy()]}, **cfg))
                out = self.run_runner(expect_rc=1)
                self.assertIs(out["pass_recorded"], False)
                saved = json.loads((self.state / "auto-prune-last.json").read_text(encoding="utf-8"))
                self.assertIs(saved["pass_recorded"], False)
        self.set_ont_cfg({"policies": [make_policy()], "record_pass_outcome": "already_applied"})
        self.assertIs(self.run_runner(expect_rc=0)["pass_recorded"], True)
        svc = (DEPLOY / "ap-disk-auto-prune.service").read_text(encoding="utf-8")
        tmr = (DEPLOY / "ap-disk-auto-prune.timer").read_text(encoding="utf-8")
        for needle in ("Slice=agents.slice", "Nice=19", "IOSchedulingClass=idle", "Environment=ONT_ROLE=prune_runner", "ProtectSystem=full"):
            self.assertIn(needle, svc)
        self.assertIn("Persistent=true", tmr)
        self.assertIn("00/2:", tmr)

    # spec: specs/ap/archive.md#R65
    def test_enforce_gate_blocks_middle_record_counts_and_continues_uploads(self):
        self.set_ont_cfg({
            "policies": [make_policy(mode="enforce")],
            "gate_answers": {"ap-archive:agy-sessions:g2": "grace_not_elapsed"},
        })
        self.seed_log([
            make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
            make_rec("p1", state="pruned", size=50, bytes_freed=10, prune_policy_id="pol-v3-1"),
            make_rec("g1", state="restorable", size=100),
            make_rec("g2", state="restorable", size=200),
            make_rec("g3", state="restorable", size=300),
        ])
        self.set_archive_cfg({"uploads": {"agy-sessions": [make_rec("u1", state="verified", size=400)]}})
        out = self.run_runner()
        cs = out["classes"]["agy-sessions"]
        pruned_ids = [c[1] for c in self.archive_calls() if c[0] == "prune"]
        gate_targets = [c["body"]["parameters"]["archive_word_target"] for c in self.ont_calls() if c["args"] == ["fn", "sql_auto_prune_gate_ok"]]
        self.assertEqual((out["status"], cs["error"]), ("ok", None))
        self.assertEqual(pruned_ids, ["p1", "g1", "g3", "u1"])
        self.assertEqual((cs["pruned"], cs["uploaded"], cs["gate_blocked"], cs["gate"]), (4, 1, 1, {"grace_not_elapsed": 1}))
        self.assertNotIn("ap-archive:agy-sessions:p1", gate_targets)
        self.assertIn("ap-archive:agy-sessions:g2", gate_targets)

    # spec: specs/ap/archive.md#R65
    def test_fresh_upload_blocked_by_grace_then_pruned_one_day_later(self):
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1")])
        self.set_ont_cfg({
            "policies": [make_policy(mode="enforce")],
            "gate_answers": {"ap-archive:agy-sessions:u1": "grace_not_elapsed"},
        })
        self.set_archive_cfg({"uploads": {"agy-sessions": [make_rec("u1", state="verified", size=150)]}})
        out1 = self.run_runner(now_iso="2026-12-26T18:00:00Z")
        calls1 = self.archive_calls()
        cs1 = out1["classes"]["agy-sessions"]
        self.assertEqual((out1["status"], cs1["error"], cs1["uploaded"], cs1["proved"], cs1["pruned"]), ("ok", None, 1, 1, 0))
        self.assertEqual((cs1["gate_blocked"], cs1["gate"]), (1, {"grace_not_elapsed": 1}))
        self.assertFalse(any(c[0] == "prune" for c in calls1))
        prove_idx = calls1.index(["prove", "u1"])
        self.assertIn(["plan", "agy-sessions"], calls1[prove_idx + 1:])
        # One day later: gate now answers ok -> pruned
        self.clear_logs()
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        out2 = self.run_runner(now_iso="2026-12-27T18:00:00Z")
        cs2 = out2["classes"]["agy-sessions"]
        self.assertEqual((out2["status"], cs2["pruned"], cs2["gate_blocked"], cs2["gate"]), ("ok", 1, 0, {}))
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["u1"])

    # spec: specs/ap/archive.md#R65
    def test_every_gate_code_from_gate_and_from_prune_exit2_not_failure(self):
        mod = load_runner()
        want = ("grace_not_elapsed", "bytes_day_exceeded", "bytes_cycle_exceeded", "files_cycle_exceeded", "active_hold_blocks_prune")
        self.assertEqual(mod.GATE_CODES, want)
        for code in want:
            with self.subTest(source="gate", code=code):
                self.clear_logs()
                self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                               make_rec("g1", state="restorable", size=100), make_rec("g2", state="restorable", size=200)])
                self.set_archive_cfg({})
                self.set_ont_cfg({"policies": [make_policy(mode="enforce")], "gate_answers": {"ap-archive:agy-sessions:g1": code}})
                out = self.run_runner()
                cs = out["classes"]["agy-sessions"]
                self.assertEqual((out["status"], cs["error"], cs["pruned"], cs["gate_blocked"], cs["gate"]), ("ok", None, 1, 1, {code: 1}))
                self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["g2"])
            with self.subTest(source="prune_exit2", code=code):
                self.clear_logs()
                self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                               make_rec("g1", state="restorable", size=100), make_rec("g2", state="restorable", size=200)])
                self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
                self.set_archive_cfg({"refuse_prune": {"g1": [2, code]}})
                out = self.run_runner()
                cs = out["classes"]["agy-sessions"]
                self.assertEqual((out["status"], cs["error"], cs["pruned"], cs["gate_blocked"], cs["gate"]), ("ok", None, 1, 1, {code: 1}))
                self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["g1", "g2"])
        # policy_not_enforced in enforce is blocked (not ok)
        self.clear_logs()
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"), make_rec("g1", state="restorable", size=100)])
        self.set_archive_cfg({})
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")], "gate_answers": {"ap-archive:agy-sessions:g1": "policy_not_enforced"}})
        out_pne = self.run_runner()
        cs_pne = out_pne["classes"]["agy-sessions"]
        self.assertEqual((out_pne["status"], cs_pne["pruned"], cs_pne["gate"]), ("ok", 0, {"policy_not_enforced": 1}))
        # Missing answer in enforce sets gate_unreadable
        self.clear_logs()
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")], "gate_answers": {"ap-archive:agy-sessions:g1": "__missing__"}})
        out_miss = self.run_runner()
        self.assertEqual(out_miss["classes"]["agy-sessions"]["error"], "gate_unreadable")

    # spec: specs/ap/archive.md#R65
    def test_unknown_word_from_prune_and_exit3_gate_word_still_fail(self):
        for rc, code in ((2, "weird_refusal"), (3, "grace_not_elapsed")):
            with self.subTest(rc=rc, code=code):
                self.clear_logs()
                self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"), make_rec("g1", state="restorable", size=100)])
                self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
                self.set_archive_cfg({"refuse_prune": {"g1": [rc, code]}})
                out = self.run_runner()
                cs = out["classes"]["agy-sessions"]
                self.assertEqual((out["status"], cs["error"], cs["gate_blocked"], cs["gate"]), ("degraded", None, 0, {}))
                self.assertTrue(any(m["member"] == "archive:g1" and m["member_result"] == "failed" and m["reason_code"] == code for m in self.passes()[-1]["parameters"]["members"]))

    # spec: specs/ap/archive.md#R65
    def test_first_enforced_pass_blocked_record_does_not_count_as_the_one(self):
        for case, ont_extra, arch_cfg in (
            ("blocked_by_gate", {"gate_answers": {"ap-archive:agy-sessions:g1": "grace_not_elapsed"}}, {}),
            ("blocked_by_prune_exit2", {}, {"refuse_prune": {"g1": [2, "active_hold_blocks_prune"]}}),
        ):
            with self.subTest(case=case):
                self.clear_logs()
                self.set_ont_cfg(dict({"policies": [make_policy(key="pol-new", mode="enforce")]}, **ont_extra))
                self.set_archive_cfg(arch_cfg)
                self.seed_log([
                    make_rec("g1", state="restorable", size=100),
                    make_rec("g2", state="restorable", size=200),
                    make_rec("g3", state="restorable", size=300),
                ])
                out = self.run_runner()
                cs = out["classes"]["agy-sessions"]
                self.assertEqual((out["status"], cs["error"], cs["pruned"], cs["gate_blocked"]), ("ok", None, 1, 1))
                self.assertEqual(out["freed_bytes"], 200)
                self.assertNotIn(["prune", "g3"], [c[:2] for c in self.archive_calls()])

    # spec: specs/ap/archive.md#R65
    def test_lesson_hours_starts_mid_pass_stops_after_first_archive(self):
        mod = load_runner()
        self.seed_log([
            make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
            make_rec("g1", state="restorable", size=100),
            make_rec("g2", state="restorable", size=200),
        ])
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.set_archive_cfg({"clock_after_prune": {"g1": "2026-12-28T04:00:05Z"}})
        clock_file = self.state / "fake_clock"
        def fake_epoch():
            ts = clock_file.read_text(encoding="utf-8").strip() if clock_file.exists() else "2026-12-28T03:59:50Z"
            return mod.parse_utc(ts)
        old_term, old_int = signal.getsignal(signal.SIGTERM), signal.getsignal(signal.SIGINT)
        buf = io.StringIO()
        try:
            with mock.patch.dict(os.environ, {"AP_ARCHIVE_STATE": str(self.state), "AP_BACKUP_CONFIG": str(self.cfg_path), "AP_AUTO_PRUNE_CPU_SAMPLE_SECONDS": "0"}), \
                 mock.patch.object(mod, "current_epoch", side_effect=fake_epoch), \
                 contextlib.redirect_stdout(buf):
                rc = mod.main(["--state", str(self.state), "--config", str(self.cfg_path),
                               "--ap-archive", str(self.fake_arch), "--ont", str(self.fake_ont),
                               "--free-bytes", "10000000000", "--load-wait", "0.2", "--load-poll", "0.05"])
        finally:
            mod._TERM_REQUESTED = False
            signal.signal(signal.SIGTERM, old_term)
            signal.signal(signal.SIGINT, old_int)
        self.assertEqual(rc, 0)
        out = json.loads(buf.getvalue().strip().splitlines()[-1])
        self.assertEqual((out["status"], out["reason"], out["ended_at"]), ("ok", "lesson_hours", "2026-12-28T04:00:05Z"))
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["g1"])
        # One function answers both stop and lesson hours, and wait_for_host_room uses it.
        fd = mod.open_state_dir(str(self.state))
        try:
            with mock.patch.object(mod, "current_epoch", return_value=mod.parse_utc("2026-12-28T04:00:05Z")):
                self.assertEqual(mod.stop_reason(fd), "lesson_hours")
                self.assertEqual(mod.wait_for_host_room(0.05, 0.01, fd), "lesson_hours")
            with mock.patch.object(mod, "current_epoch", return_value=mod.parse_utc("2026-12-28T03:59:50Z")):
                self.assertIsNone(mod.stop_reason(fd))
                (self.state / "STOP").write_text("", encoding="utf-8")
                self.assertEqual(mod.stop_reason(fd), "stopped")
        finally:
            os.close(fd)

    # spec: specs/ap/archive.md#R65
    def test_bad_archive_continues_drive_stops_and_five_streak_stops(self):
        # 1) prune readback_mismatch on first of three -> other two deleted, new uploaded, degraded naming first
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                       make_rec("a1", state="restorable", size=10),
                       make_rec("a2", state="restorable", size=20),
                       make_rec("a3", state="restorable", size=30)])
        self.set_archive_cfg({"refuse_prune": {"a1": [2, "readback_mismatch"]},
                              "uploads": {"agy-sessions": [make_rec("n1", state="verified", size=40)]}})
        out = self.run_runner()
        cs = out["classes"]["agy-sessions"]
        self.assertEqual((out["status"], out["reason"], out["freed_bytes"], cs["error"], cs["pruned"], cs["uploaded"]), ("degraded", "pruned", 90, None, 3, 1))
        members = self.passes()[-1]["parameters"]["members"]
        self.assertIn({"member": "archive:a1", "member_result": "failed", "reason_code": "readback_mismatch", "detail": ""}, members)
        self.assertEqual(len([c for c in self.archive_calls() if c[:2] == ["prune", "a1"]]), 1)

        # 2) restore_mismatch in prove on first of three -> other two proved & deleted, new uploaded
        self.clear_logs()
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                       make_rec("p1", state="verified", size=10),
                       make_rec("p2", state="verified", size=20),
                       make_rec("p3", state="verified", size=30)])
        self.set_archive_cfg({"fail_prove": ["p1"], "uploads": {"agy-sessions": [make_rec("n2", state="verified", size=40)]}})
        out = self.run_runner()
        cs = out["classes"]["agy-sessions"]
        self.assertEqual((out["status"], cs["error"], cs["proved"], cs["pruned"], cs["uploaded"]), ("degraded", None, 3, 3, 1))
        self.assertTrue(any(m["member"] == "archive:p1" and m["reason_code"] == "restore_mismatch" for m in self.passes()[-1]["parameters"]["members"]))

        # 3) readback_mismatch in verify on first of three -> other two verified, proved & deleted, new uploaded
        self.clear_logs()
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                       make_rec("v1", state="uploaded", size=10),
                       make_rec("v2", state="uploaded", size=20),
                       make_rec("v3", state="uploaded", size=30)])
        self.set_archive_cfg({"fail_verify": ["v1"], "uploads": {"agy-sessions": [make_rec("n3", state="verified", size=40)]}})
        out = self.run_runner()
        cs = out["classes"]["agy-sessions"]
        self.assertEqual((out["status"], cs["error"], cs["verified"], cs["proved"], cs["pruned"], cs["uploaded"]), ("degraded", None, 2, 3, 3, 1))
        self.assertTrue(any(m["member"] == "archive:v1" and m["reason_code"] == "readback_mismatch" for m in self.passes()[-1]["parameters"]["members"]))

        # 4) A code that is the host's or the store's ends the class at the first
        self.clear_logs()
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                       make_rec("d1", state="restorable", size=10),
                       make_rec("d2", state="restorable", size=20)])
        self.set_archive_cfg({"refuse_prune": {"d1": [2, "store_unreadable"]}})
        out = self.run_runner()
        cs = out["classes"]["agy-sessions"]
        self.assertEqual((out["status"], cs["error"], cs["pruned"]), ("degraded", "store_unreadable", 0))
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["d1"])
        self.assertTrue(any(m["member"] == "class:agy-sessions" and m["reason_code"] == "store_unreadable" for m in self.passes()[-1]["parameters"]["members"]))

        # 4b) One lost or broken Drive object, or one that never comes to an end, is a failure of that archive
        for code in ("remote_failed", "stream_failed", "store_record_failed"):
            with self.subTest(code=code):
                self.clear_logs()
                self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                               make_rec("e1", state="restorable", size=10),
                               make_rec("e2", state="restorable", size=20)])
                self.set_archive_cfg({"refuse_prune": {"e1": [3, code]}})
                out = self.run_runner()
                cs = out["classes"]["agy-sessions"]
                self.assertEqual((out["status"], cs["error"], cs["pruned"], cs["failed_archives"]), ("degraded", None, 1, 1))

        # 5) Five bad ones one after another end the class
        self.clear_logs()
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1")] +
                      [make_rec(f"b{i}", state="restorable", size=10) for i in range(6)])
        self.set_archive_cfg({"refuse_prune": {f"b{i}": [2, "readback_mismatch"] for i in range(6)}})
        out = self.run_runner()
        cs = out["classes"]["agy-sessions"]
        self.assertEqual(cs["error"], "readback_mismatch")
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["b0", "b1", "b2", "b3", "b4"])

        # 5b) The next pass takes what failed last; so many bad ones never keep a good one, or a new one, away
        last = (self.state / "auto-prune-last.json").read_text()
        self.clear_logs()
        (self.state / "auto-prune-last.json").write_text(last)
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1")] +
                      [make_rec(f"b{i}", state="restorable", size=10) for i in range(7)])
        self.set_archive_cfg({"refuse_prune": {f"b{i}": [2, "readback_mismatch"] for i in range(6)},
                              "uploads": {"agy-sessions": [make_rec("n5", state="verified", size=40)]}})
        out = self.run_runner()
        cs = out["classes"]["agy-sessions"]
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["b5", "b6", "b0", "b1", "b2", "b3", "b4", "n5"])
        self.assertEqual((out["status"], cs["error"], cs["pruned"], cs["uploaded"]), ("degraded", None, 2, 1))
        self.assertEqual(out["failed_ids"], ["b5", "b0", "b1", "b2", "b3", "b4"])

        # 5a) First enforced pass: a prune that began and then failed is the one: no second archive is pruned.
        # Sending goes on, else one archive that always fails would keep every new one on this disk (walk, seed 5724).
        for code, rc in (("delete_failed", 3), ("stream_failed", 3), ("delete_failed", 143)):
            with self.subTest(first=code, rc=rc):
                self.clear_logs()
                self.seed_log([make_rec("g1", state="restorable", size=10), make_rec("g2", state="restorable", size=20)])
                self.set_archive_cfg({"refuse_prune": {"g1": [rc, code]}, "uploads": {"agy-sessions": [make_rec("n4", state="verified", size=40)]}})
                out = self.run_runner()
                cs = out["classes"]["agy-sessions"]
                self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["g1"])
                self.assertEqual((out["status"], cs["pruned"], cs["begun"], cs["uploaded"], cs["failed_archives"]), ("degraded", 0, 1, 1, 1))
        # ... and one that was refused before any delete is not the one.
        self.clear_logs()
        self.seed_log([make_rec("g1", state="restorable", size=10), make_rec("g2", state="restorable", size=20), make_rec("g3", state="restorable", size=20)])
        self.set_archive_cfg({"refuse_prune": {"g1": [2, "readback_mismatch"]}})
        cs = self.run_runner()["classes"]["agy-sessions"]
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["g1", "g2"])
        self.assertEqual((cs["pruned"], cs["begun"], cs["failed_archives"]), (1, 1, 1))

        # 6) Over 20 failed archives: at most 20 archive:<id> members and counts say how many more
        self.clear_logs()
        recs = [make_rec("old", state="closed", prune_policy_id="pol-v3-1")]
        refuse = {}
        for i in range(21):
            recs.append(make_rec(f"x{i:02d}a", state="restorable", size=10))
            recs.append(make_rec(f"x{i:02d}b", state="restorable", size=10))
            refuse[f"x{i:02d}a"] = [2, "readback_mismatch"]
        self.seed_log(recs)
        self.set_archive_cfg({"refuse_prune": refuse})
        out = self.run_runner()
        cs = out["classes"]["agy-sessions"]
        arch_members = [m for m in self.passes()[-1]["parameters"]["members"] if m["member"].startswith("archive:")]
        self.assertEqual((out["status"], cs["error"], len(arch_members), cs["failed_archives"], cs["failed_archives_more"]), ("degraded", None, 20, 21, 1))

    # spec: specs/ap/archive.md#R65
    def test_gate_archive_state_invalid_heals_via_prove_or_fails_archive(self):
        # Healed and deleted in the same pass
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                       make_rec("h1", state="restorable", size=100)])
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")],
                          "gate_answers": {"ap-archive:agy-sessions:h1": "archive_state_invalid"}})
        self.set_archive_cfg({"heal_prove": ["h1"]})
        out = self.run_runner()
        cs = out["classes"]["agy-sessions"]
        self.assertEqual((out["status"], cs["error"], cs["pruned"], cs["gate_blocked"]), ("ok", None, 1, 0))
        self.assertIn(["prove", "h1"], self.archive_calls())
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["h1"])

        # Still archive_state_invalid after prove -> failure of this archive, never gate_blocked
        self.clear_logs()
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                       make_rec("h2", state="restorable", size=100),
                       make_rec("h3", state="restorable", size=200)])
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")],
                          "gate_answers": {"ap-archive:agy-sessions:h2": "archive_state_invalid"}})
        self.set_archive_cfg({})
        out2 = self.run_runner()
        cs2 = out2["classes"]["agy-sessions"]
        self.assertEqual((out2["status"], cs2["error"], cs2["pruned"], cs2["gate_blocked"]), ("degraded", None, 1, 0))
        self.assertEqual(len([c for c in self.archive_calls() if c == ["prove", "h2"]]), 1)
        self.assertTrue(any(m["member"] == "archive:h2" and m["reason_code"] == "archive_state_invalid" for m in self.passes()[-1]["parameters"]["members"]))


    # spec: specs/ap/archive.md#R65
    def test_second_policy_during_gate_stops_prune(self):
        # Order G Walk 1 seed=649: shrunk=[{"pass_idx": 1, "at_call": 2, "kind": "other_policy", "k": 4}]
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                       make_rec("g1", state="restorable", size=500)])
        self.set_ont_cfg({"policies": [make_policy(key="pol-v3-1", mode="enforce")],
                          "add_policy_on_gate": make_policy(key="pol-extra-2", mode="enforce")})
        out = self.run_runner()
        self.assertEqual([c for c in self.archive_calls() if c[0] == "prune"], [])
        self.assertEqual(out["classes"]["agy-sessions"]["pruned"], 0)


    # spec: specs/ap/archive.md#R65
    def test_stop_during_final_policy_recheck_stops_prune(self):
        # Order G Walk 1 seed=11780: shrunk=[{"pass_idx": 0, "at_call": 3, "kind": "stop", "k": 4}]
        # search 1: pass start; search 2: handle_restorable start; search 3: after wait_for_host_room.
        self.seed_log([make_rec("p1", state="pruned", size=380, prune_policy_id="pol-v3-1")])
        self.set_ont_cfg({"policies": [make_policy(key="pol-v3-1", mode="enforce")], "stop_on_search": 3})
        out = self.run_runner()
        self.assertEqual([c for c in self.archive_calls() if c[0] == "prune"], [])
        self.assertEqual(out["reason"], "stopped")

    # spec: specs/ap/archive.md#R65
    def test_policy_apply_refused_ends_the_class(self):
        # Cell 1: two restorable archives, store refuses the first -> one prune, no upload, degraded
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                       make_rec("r1", state="restorable", size=900),
                       make_rec("r2", state="restorable", size=200)])
        self.set_archive_cfg({"fail_after_pruned": {"r1": 700},
                              "uploads": {"agy-sessions": [make_rec("n1", state="verified", size=40)]}})
        out = self.run_runner()
        cs = out["classes"]["agy-sessions"]
        self.assertEqual((out["status"], out["reason"], out["freed_bytes"]), ("degraded", "nothing_to_do", 700))
        self.assertEqual((cs["error"], cs["pruned"], cs["failed_archives"], cs["uploaded"]), ("policy_apply_refused", 0, 1, 0))
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1"])
        self.assertEqual([c for c in self.archive_calls() if c == ["upload", "agy-sessions"]], [])
        members = self.passes()[-1]["parameters"]["members"]
        self.assertIn({"member": "archive:r1", "member_result": "failed", "reason_code": "policy_apply_refused", "detail": ""}, members)
        self.assertIn({"member": "class:agy-sessions", "member_result": "failed", "reason_code": "policy_apply_refused", "detail": ""}, members)
        saved_log = (self.state / "log.jsonl").read_text()
        saved_last = (self.state / "auto-prune-last.json").read_text()

        # Cell 2: next pass with store healthy -> first (pruned w/ policy id) closed first, then second has its turn
        self.clear_logs()
        (self.state / "log.jsonl").write_text(saved_log)
        (self.state / "auto-prune-last.json").write_text(saved_last)
        self.set_archive_cfg({"close_pruned": ["r1"]})
        out2 = self.run_runner()
        cs2 = out2["classes"]["agy-sessions"]
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1", "r2"])
        self.assertEqual((out2["status"], out2["reason"], cs2["error"], cs2["pruned"], cs2["failed_archives"]), ("ok", "pruned", None, 2, 0))
        self.assertEqual(out2["freed_bytes"], 200)
        log_by_id = {o["id"]: o for o in (json.loads(l) for l in (self.state / "log.jsonl").read_text().splitlines() if l.strip())}
        self.assertEqual(log_by_id["r1"]["state"], "closed")
        self.assertEqual(log_by_id["r2"]["state"], "closed")

        # Cell 3: next pass with store still refusing -> no second prune and no upload
        self.clear_logs()
        (self.state / "log.jsonl").write_text(saved_log)
        (self.state / "auto-prune-last.json").write_text(saved_last)
        self.set_archive_cfg({"fail_after_pruned": {"r1": 700},
                              "uploads": {"agy-sessions": [make_rec("n1", state="verified", size=40)]}})
        out3 = self.run_runner()
        cs3 = out3["classes"]["agy-sessions"]
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1"])
        self.assertEqual([c for c in self.archive_calls() if c == ["upload", "agy-sessions"]], [])
        self.assertEqual((out3["status"], cs3["error"], cs3["pruned"], cs3["failed_archives"], cs3["uploaded"]), ("degraded", "policy_apply_refused", 0, 1, 0))
        members3 = self.passes()[-1]["parameters"]["members"]
        self.assertIn({"member": "archive:r1", "member_result": "failed", "reason_code": "policy_apply_refused", "detail": ""}, members3)
        self.assertIn({"member": "class:agy-sessions", "member_result": "failed", "reason_code": "policy_apply_refused", "detail": ""}, members3)

    # spec: specs/ap/archive.md#R65
    def test_prune_failed_after_log_pruned_ends_class(self):
        # (a) two restorable archives, first ends with timeout after log says pruned -> one prune, no upload
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                       make_rec("r1", state="restorable", size=900),
                       make_rec("r2", state="restorable", size=200)])
        self.set_archive_cfg({"fail_after_pruned": {"r1": {"bytes_freed": 700, "sleep": 10}},
                              "uploads": {"agy-sessions": [make_rec("n1", state="verified", size=40)]}})
        out_a = self.run_runner(extra=("--verb-timeout", "1.5", "--term-grace", "0.1"))
        cs_a = out_a["classes"]["agy-sessions"]
        self.assertEqual((out_a["status"], out_a["freed_bytes"]), ("degraded", 700))
        self.assertEqual((cs_a["error"], cs_a["pruned"], cs_a["failed_archives"], cs_a["uploaded"]), ("timeout", 0, 1, 0))
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1"])
        self.assertEqual([c for c in self.archive_calls() if c == ["upload", "agy-sessions"]], [])
        members_a = self.passes()[-1]["parameters"]["members"]
        self.assertIn({"member": "archive:r1", "member_result": "failed", "reason_code": "timeout", "detail": ""}, members_a)
        self.assertIn({"member": "class:agy-sessions", "member_result": "failed", "reason_code": "timeout", "detail": ""}, members_a)
        saved_log_a = (self.state / "log.jsonl").read_text()
        saved_last_a = (self.state / "auto-prune-last.json").read_text()

        # (d) next pass after (a), store healthy -> first is finished first, then the second
        self.clear_logs()
        (self.state / "log.jsonl").write_text(saved_log_a)
        (self.state / "auto-prune-last.json").write_text(saved_last_a)
        self.set_archive_cfg({"close_pruned": ["r1"]})
        out_d = self.run_runner()
        cs_d = out_d["classes"]["agy-sessions"]
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1", "r2"])
        self.assertEqual((out_d["status"], cs_d["error"], cs_d["pruned"], cs_d["failed_archives"]), ("ok", None, 2, 0))
        log_d = {o["id"]: o for o in (json.loads(l) for l in (self.state / "log.jsonl").read_text().splitlines() if l.strip())}
        self.assertEqual(log_d["r1"]["state"], "closed")
        self.assertEqual(log_d["r2"]["state"], "closed")

        # (b) same as (a) with exit 1 and no error line -> one prune, no upload, exit_1
        self.clear_logs()
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                       make_rec("r1", state="restorable", size=900),
                       make_rec("r2", state="restorable", size=200)])
        self.set_archive_cfg({"fail_after_pruned": {"r1": {"bytes_freed": 700, "rc": 1, "no_err": True}},
                              "uploads": {"agy-sessions": [make_rec("n1", state="verified", size=40)]}})
        out_b = self.run_runner()
        cs_b = out_b["classes"]["agy-sessions"]
        self.assertEqual((out_b["status"], out_b["freed_bytes"]), ("degraded", 700))
        self.assertEqual((cs_b["error"], cs_b["pruned"], cs_b["failed_archives"], cs_b["uploaded"]), ("exit_1", 0, 1, 0))
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1"])
        self.assertEqual([c for c in self.archive_calls() if c == ["upload", "agy-sessions"]], [])
        members_b = self.passes()[-1]["parameters"]["members"]
        self.assertIn({"member": "archive:r1", "member_result": "failed", "reason_code": "exit_1", "detail": ""}, members_b)
        self.assertIn({"member": "class:agy-sessions", "member_result": "failed", "reason_code": "exit_1", "detail": ""}, members_b)

        # (c) first ends with exit 3 and record still restorable -> second has its turn
        self.clear_logs()
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                       make_rec("r1", state="restorable", size=900),
                       make_rec("r2", state="restorable", size=200)])
        self.set_archive_cfg({"fail_prune": ["r1"],
                              "uploads": {"agy-sessions": [make_rec("n1", state="verified", size=40)]}})
        out_c = self.run_runner()
        cs_c = out_c["classes"]["agy-sessions"]
        self.assertEqual((out_c["status"], cs_c["error"], cs_c["pruned"], cs_c["failed_archives"], cs_c["uploaded"]), ("degraded", None, 2, 1, 1))
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1", "r2", "n1"])
        members_c = self.passes()[-1]["parameters"]["members"]
        self.assertIn({"member": "archive:r1", "member_result": "failed", "reason_code": "delete_failed", "detail": ""}, members_c)
        self.assertFalse(any(m["member"] == "class:agy-sessions" for m in members_c))

    # spec: specs/ap/archive.md#R65
    def test_gate_refusal_on_pruned_record_ends_class(self):
        # (a) r1 pruned with prune_policy_id, refused with active_hold_blocks_prune, r2 restorable -> one prune, no upload, degraded
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                       make_rec("r1", state="pruned", size=900, bytes_freed=900, prune_policy_id="pol-v3-1"),
                       make_rec("r2", state="restorable", size=200)])
        self.set_archive_cfg({"refuse_prune": {"r1": [2, "active_hold_blocks_prune"]},
                              "uploads": {"agy-sessions": [make_rec("n1", state="verified", size=40)]}})
        out_a = self.run_runner()
        cs_a = out_a["classes"]["agy-sessions"]
        self.assertEqual(out_a["status"], "degraded")
        self.assertEqual((cs_a["error"], cs_a["pruned"], cs_a["gate_blocked"], cs_a["gate"], cs_a["failed_archives"], cs_a["uploaded"]),
                         ("active_hold_blocks_prune", 0, 1, {"active_hold_blocks_prune": 1}, 1, 0))
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1"])
        self.assertEqual([c for c in self.archive_calls() if c == ["upload", "agy-sessions"]], [])
        members_a = self.passes()[-1]["parameters"]["members"]
        self.assertIn({"member": "archive:r1", "member_result": "failed", "reason_code": "active_hold_blocks_prune", "detail": ""}, members_a)
        self.assertIn({"member": "class:agy-sessions", "member_result": "failed", "reason_code": "active_hold_blocks_prune", "detail": ""}, members_a)
        self.assertEqual(out_a["failed_ids"], ["r1"])
        saved_log_a = (self.state / "log.jsonl").read_text()
        saved_last_a = (self.state / "auto-prune-last.json").read_text()

        # (c) the pass after (a) with the hold gone -> r1 is finished first, then r2
        self.clear_logs()
        (self.state / "log.jsonl").write_text(saved_log_a)
        (self.state / "auto-prune-last.json").write_text(saved_last_a)
        self.set_archive_cfg({"close_pruned": ["r1"]})
        out_c = self.run_runner()
        cs_c = out_c["classes"]["agy-sessions"]
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1", "r2"])
        self.assertEqual((out_c["status"], cs_c["error"], cs_c["pruned"], cs_c["failed_archives"]), ("ok", None, 2, 0))
        log_c = {o["id"]: o for o in (json.loads(l) for l in (self.state / "log.jsonl").read_text().splitlines() if l.strip())}
        self.assertEqual(log_c["r1"]["state"], "closed")
        self.assertEqual(log_c["r2"]["state"], "closed")
        self.assertEqual(out_c["failed_ids"], [])

        # (b) r1 restorable with the same refusal -> r2 has its turn, no failure
        self.clear_logs()
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                       make_rec("r1", state="restorable", size=900),
                       make_rec("r2", state="restorable", size=200)])
        self.set_archive_cfg({"refuse_prune": {"r1": [2, "active_hold_blocks_prune"]},
                              "uploads": {"agy-sessions": [make_rec("n1", state="verified", size=40)]}})
        out_b = self.run_runner()
        cs_b = out_b["classes"]["agy-sessions"]
        self.assertEqual(out_b["status"], "ok")
        self.assertEqual((cs_b["error"], cs_b["pruned"], cs_b["gate_blocked"], cs_b["gate"], cs_b["failed_archives"], cs_b["uploaded"]),
                         (None, 2, 1, {"active_hold_blocks_prune": 1}, 0, 1))
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1", "r2", "n1"])
        members_b = self.passes()[-1]["parameters"]["members"]
        self.assertFalse(any(m["member"].startswith(("archive:", "class:")) for m in members_b))

    # spec: specs/ap/archive.md#R65
    def test_begun_archive_stops_class_and_runs_first_next_pass(self):
        cases = (
            ("timeout_partial", {"fail_after_partial": {"r1": {"bytes_freed": 500, "sleep": 10}}}, "timeout", 500, ("--verb-timeout", "1.5", "--term-grace", "0.1")),
            ("kill_mark", {"fail_after_mark": {"r1": {"sigkill": True}}}, "exit_-9", 0, ()),
            ("exit1_mark", {"fail_after_mark": {"r1": {"rc": 1, "no_err": True}}}, "exit_1", 0, ()),
            ("exit3_mark", {"fail_after_mark": {"r1": {"rc": 3, "code": "delete_failed"}}}, "delete_failed", 0, ()),
        )
        for name, acfg, want_code, want_freed, extra in cases:
            with self.subTest(case=name):
                self.clear_logs()
                self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
                self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                               make_rec("r1", state="restorable", size=900),
                               make_rec("r2", state="restorable", size=200)])
                self.set_archive_cfg(dict(acfg, uploads={"agy-sessions": [make_rec("n1", state="verified", size=40)]}))
                out = self.run_runner(extra=extra)
                cs = out["classes"]["agy-sessions"]
                self.assertEqual((out["status"], out["freed_bytes"]), ("degraded", want_freed))
                self.assertEqual((cs["error"], cs["pruned"], cs["failed_archives"], cs["uploaded"]), (want_code, 0, 1, 0))
                self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1"])
                self.assertEqual([c for c in self.archive_calls() if c == ["upload", "agy-sessions"]], [])
                members = self.passes()[-1]["parameters"]["members"]
                self.assertIn({"member": "archive:r1", "member_result": "failed", "reason_code": want_code, "detail": ""}, members)
                self.assertIn({"member": "class:agy-sessions", "member_result": "failed", "reason_code": want_code, "detail": ""}, members)
                saved_log = (self.state / "log.jsonl").read_text()
                saved_last = (self.state / "auto-prune-last.json").read_text()
                self.clear_logs()
                (self.state / "log.jsonl").write_text(saved_log)
                (self.state / "auto-prune-last.json").write_text(saved_last)
                self.set_archive_cfg({})
                out2 = self.run_runner()
                cs2 = out2["classes"]["agy-sessions"]
                self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1", "r2"])
                self.assertEqual((out2["status"], cs2["error"], cs2["pruned"], cs2["failed_archives"]), ("ok", None, 2, 0))

        # Policy search failing once on pruned r1 and on begun restorable r1 ends the pass with policy_changed
        for name, r1_rec in (
            ("search_fail_pruned", make_rec("r1", state="pruned", size=900, bytes_freed=900, prune_policy_id="pol-v3-1")),
            ("search_fail_begun_restorable", make_rec("r1", state="restorable", size=900, prune_begun="pol-v3-1")),
        ):
            with self.subTest(case=name):
                self.clear_logs()
                self.set_ont_cfg({"policies": [make_policy(mode="enforce")], "fail_search_once": 2})
                self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                               r1_rec,
                               make_rec("r2", state="restorable", size=200)])
                self.set_archive_cfg({"uploads": {"agy-sessions": [make_rec("n1", state="verified", size=40)]}})
                out = self.run_runner()
                cs = out["classes"]["agy-sessions"]
                self.assertEqual(out["reason"], "policy_changed")
                self.assertEqual([c for c in self.archive_calls() if c[0] == "prune"], [])
                self.assertEqual([c for c in self.archive_calls() if c == ["upload", "agy-sessions"]], [])
                self.assertEqual((cs["pruned"], cs["uploaded"]), (0, 0))
                saved_log = (self.state / "log.jsonl").read_text()
                self.clear_logs()
                (self.state / "log.jsonl").write_text(saved_log)
                self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
                self.set_archive_cfg({"close_pruned": ["r1"]})
                out2 = self.run_runner()
                self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1", "r2"])
                self.assertEqual(out2["status"], "ok")

        # Gate refusal before the prune on a begun restorable r1 ends the class, then next pass r1 first then r2
        self.clear_logs()
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")],
                          "gate_answers": {"ap-archive:agy-sessions:r1": "active_hold_blocks_prune"}})
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                       make_rec("r1", state="restorable", size=900, prune_begun="pol-v3-1"),
                       make_rec("r2", state="restorable", size=200)])
        self.set_archive_cfg({"uploads": {"agy-sessions": [make_rec("n1", state="verified", size=40)]}})
        out = self.run_runner()
        cs = out["classes"]["agy-sessions"]
        self.assertEqual(out["status"], "degraded")
        self.assertEqual((cs["error"], cs["pruned"], cs["gate_blocked"], cs["failed_archives"], cs["uploaded"]),
                         ("active_hold_blocks_prune", 0, 1, 1, 0))
        self.assertEqual([c for c in self.archive_calls() if c[0] == "prune"], [])
        self.assertEqual([c for c in self.archive_calls() if c == ["upload", "agy-sessions"]], [])
        saved_log = (self.state / "log.jsonl").read_text()
        saved_last = (self.state / "auto-prune-last.json").read_text()
        self.clear_logs()
        (self.state / "log.jsonl").write_text(saved_log)
        (self.state / "auto-prune-last.json").write_text(saved_last)
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.set_archive_cfg({})
        out2 = self.run_runner()
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1", "r2"])
        self.assertEqual((out2["status"], out2["classes"]["agy-sessions"]["pruned"]), ("ok", 2))

        # Exit 3 and timeout without a mark: r2 has its turn and sending goes on
        for name, acfg, want_code, extra in (
            ("exit3_unmarked", {"fail_prune": ["r1"]}, "delete_failed", ()),
            ("timeout_unmarked", {"timeout_no_mark": {"r1": 10}}, "timeout", ("--verb-timeout", "1.5", "--term-grace", "0.1")),
        ):
            with self.subTest(case=name):
                self.clear_logs()
                self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
                self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                               make_rec("r1", state="restorable", size=900),
                               make_rec("r2", state="restorable", size=200)])
                self.set_archive_cfg(dict(acfg, uploads={"agy-sessions": [make_rec("n1", state="verified", size=40)]}))
                out = self.run_runner(extra=extra)
                cs = out["classes"]["agy-sessions"]
                self.assertEqual((out["status"], cs["error"], cs["pruned"], cs["failed_archives"], cs["uploaded"]),
                                 ("degraded", None, 2, 1, 1))
                self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1", "r2", "n1"])
                members = self.passes()[-1]["parameters"]["members"]
                self.assertIn({"member": "archive:r1", "member_result": "failed", "reason_code": want_code, "detail": ""}, members)
                self.assertFalse(any(m["member"] == "class:agy-sessions" for m in members))

    # spec: specs/ap/archive.md#R65
    def test_k8_cell_f_exit_zero_with_mark_ends_class_degraded(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                       make_rec("r1", state="restorable", size=900),
                       make_rec("r2", state="restorable", size=200)])
        self.set_archive_cfg({"prune_stay_restorable_marked": ["r1"],
                              "uploads": {"agy-sessions": [make_rec("n1", state="verified", size=40)]}})
        out = self.run_runner()
        cs = out["classes"]["agy-sessions"]
        self.assertEqual(out["status"], "degraded")
        self.assertEqual((cs["error"], cs["pruned"], cs["failed_archives"], cs["uploaded"]),
                         ("prune_unfinished", 0, 1, 0))
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1"])
        self.assertEqual([c for c in self.archive_calls() if c == ["upload", "agy-sessions"]], [])
        members = self.passes()[-1]["parameters"]["members"]
        self.assertIn({"member": "archive:r1", "member_result": "failed", "reason_code": "prune_unfinished", "detail": ""}, members)
        self.assertIn({"member": "class:agy-sessions", "member_result": "failed", "reason_code": "prune_unfinished", "detail": ""}, members)

    # spec: specs/ap/archive.md#R65
    def test_prune_zero_freed_exit_zero_pruned_ends_class_and_runs_first_next_pass(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([make_rec("old", state="closed", prune_policy_id="pol-v3-1"),
                       make_rec("r1", state="restorable", size=900),
                       make_rec("r2", state="restorable", size=200)])
        self.set_archive_cfg({"prune_zero_freed": ["r1"],
                              "uploads": {"agy-sessions": [make_rec("n1", state="verified", size=40)]}})
        out = self.run_runner()
        cs = out["classes"]["agy-sessions"]
        self.assertEqual((out["status"], out["freed_bytes"]), ("degraded", 0))
        self.assertEqual((cs["error"], cs["pruned"], cs["failed_archives"], cs["uploaded"]),
                         ("prune_unfinished", 0, 1, 0))
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1"])
        self.assertEqual([c for c in self.archive_calls() if c == ["upload", "agy-sessions"]], [])
        members = self.passes()[-1]["parameters"]["members"]
        self.assertIn({"member": "archive:r1", "member_result": "failed", "reason_code": "prune_unfinished", "detail": ""}, members)
        self.assertIn({"member": "class:agy-sessions", "member_result": "failed", "reason_code": "prune_unfinished", "detail": ""}, members)
        saved_log = (self.state / "log.jsonl").read_text()
        saved_last = (self.state / "auto-prune-last.json").read_text()

        # Next pass takes r1 (pruned with prune_policy_id) first, then r2
        self.clear_logs()
        (self.state / "log.jsonl").write_text(saved_log)
        (self.state / "auto-prune-last.json").write_text(saved_last)
        self.set_archive_cfg({"close_pruned": ["r1"]})
        out2 = self.run_runner()
        cs2 = out2["classes"]["agy-sessions"]
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["r1", "r2"])
        self.assertEqual((out2["status"], cs2["error"], cs2["pruned"], cs2["failed_archives"]), ("ok", None, 2, 0))
        log_by_id = {o["id"]: o for o in (json.loads(l) for l in (self.state / "log.jsonl").read_text().splitlines() if l.strip())}
        self.assertEqual(log_by_id["r1"]["state"], "closed")
        self.assertEqual(log_by_id["r2"]["state"], "closed")

    # spec: specs/ap/archive.md#R65
    def test_dry_run_begun_failing_prove_continues_and_uploads(self):
        for name, arch_cfg, want_code in (
            ("prove_fails", {"fail_prove": ["r1"], "uploads": {"agy-sessions": [make_rec("n1", state="verified", size=40)]}}, "restore_mismatch"),
            ("repeat_state_invalid", {"uploads": {"agy-sessions": [make_rec("n1", state="verified", size=40)]}}, "archive_state_invalid"),
        ):
            with self.subTest(case=name):
                self.clear_logs()
                self.set_ont_cfg({
                    "policies": [make_policy(mode="dry_run")],
                    "gate_answers": {
                        "ap-archive:agy-sessions:r1": "archive_state_invalid",
                        "ap-archive:agy-sessions:r2": "ok",
                    },
                })
                self.seed_log([
                    make_rec("r1", state="restorable", size=900, prune_begun="pol-v3-1"),
                    make_rec("r2", state="restorable", size=200),
                ])
                self.set_archive_cfg(arch_cfg)
                out = self.run_runner()
                cs = out["classes"]["agy-sessions"]
                self.assertEqual(out["status"], "degraded")
                self.assertEqual((cs["error"], cs["failed_archives"], cs["dry_run_eligible"], cs["uploaded"]), (None, 1, 2, 1))
                self.assertIn(["prove", "r1"], self.archive_calls())
                self.assertIn(["upload", "agy-sessions"], self.archive_calls())
                gate_targets = [c["body"]["parameters"]["archive_word_target"] for c in self.ont_calls() if c["args"] == ["fn", "sql_auto_prune_gate_ok"]]
                self.assertIn("ap-archive:agy-sessions:r2", gate_targets)
                members = self.passes()[-1]["parameters"]["members"]
                self.assertIn({"member": "archive:r1", "member_result": "failed", "reason_code": want_code, "detail": ""}, members)
                self.assertFalse(any(m["member"] == "class:agy-sessions" for m in members))


    # spec: specs/ap/archive.md#R65
    def test_two_failing_pruned_and_one_healthy_pruned_closes_healthy_and_keeps_failed_ids(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([make_rec("f1", state="pruned", size=100, prune_policy_id="pol-v3-1"),
                       make_rec("f2", state="pruned", size=100, prune_policy_id="pol-v3-1"),
                       make_rec("h", state="pruned", size=100, prune_policy_id="pol-v3-1")])
        self.set_archive_cfg({"fail_prune": ["f1", "f2"], "close_pruned": ["h"]})
        results = []
        for _ in range(3):
            (self.state / "archive_calls.jsonl").unlink(missing_ok=True)
            (self.state / "ont_calls.jsonl").unlink(missing_ok=True)
            out = self.run_runner()
            results.append((out, [c[1] for c in self.archive_calls() if c[0] == "prune"]))
        (out1, p1), (out2, p2), (out3, p3) = results
        self.assertEqual((p1, out1["failed_ids"]), (["f1"], ["f1"]))
        self.assertEqual((p2, out2["failed_ids"]), (["f2"], ["f1", "f2"]))
        self.assertEqual((p3, out3["failed_ids"]), (["h", "f1"], ["f2", "f1"]))
        log_by_id = {o["id"]: o for o in (json.loads(l) for l in (self.state / "log.jsonl").read_text().splitlines() if l.strip())}
        self.assertEqual((log_by_id["f1"]["state"], log_by_id["f2"]["state"], log_by_id["h"]["state"]), ("pruned", "pruned", "closed"))

    # spec: specs/ap/archive.md#R65
    def test_failing_pruned_and_once_failing_healthy_pruned_rotate_and_close_healthy(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([make_rec("f0", state="pruned", size=100, prune_policy_id="pol-v3-1"),
                       make_rec("h1", state="pruned", size=100, prune_policy_id="pol-v3-1")])
        cfgs = [
            {"fail_prune": ["f0"], "close_pruned": ["h1"]},
            {"fail_prune": ["f0", "h1"], "close_pruned": ["h1"]},
            {"fail_prune": ["f0"], "close_pruned": ["h1"]},
            {"fail_prune": ["f0"], "close_pruned": ["h1"]},
        ]
        results = []
        for cfg in cfgs:
            self.set_archive_cfg(cfg)
            (self.state / "archive_calls.jsonl").unlink(missing_ok=True)
            (self.state / "ont_calls.jsonl").unlink(missing_ok=True)
            out = self.run_runner()
            results.append((out, [c[1] for c in self.archive_calls() if c[0] == "prune"]))
        (o1, p1), (o2, p2), (o3, p3), (o4, p4) = results
        self.assertEqual((p1, o1["failed_ids"]), (["f0"], ["f0"]))
        self.assertEqual((p2, o2["failed_ids"]), (["h1"], ["f0", "h1"]))
        self.assertEqual((p3, o3["failed_ids"]), (["f0"], ["h1", "f0"]))
        self.assertEqual((p4, o4["failed_ids"]), (["h1", "f0"], ["f0"]))
        log_by_id = {o["id"]: o for o in (json.loads(l) for l in (self.state / "log.jsonl").read_text().splitlines() if l.strip())}
        self.assertEqual((log_by_id["f0"]["state"], log_by_id["h1"]["state"]), ("pruned", "closed"))


if __name__ == "__main__":
    unittest.main()
