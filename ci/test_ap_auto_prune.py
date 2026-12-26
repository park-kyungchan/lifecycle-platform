#!/usr/bin/env python3
"""Tests for scripts/ap-auto-prune and deploy/ap-disk-auto-prune.{service,timer}."""
import fcntl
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
NOW_ISO = "2026-12-26T08:00:00Z"
NOW_EP = 1798272000

FAKE_ARCHIVE = textwrap.dedent("""\
    #!/usr/bin/env python3
    import json, os, signal, sys, time
    state = os.environ["AP_ARCHIVE_STATE"]
    cfg = json.load(open(os.path.join(state, "fake_archive.json")))
    calls_path = os.path.join(state, "archive_calls.jsonl")
    log_path = os.path.join(state, "log.jsonl")
    args = sys.argv[1:]
    with open(calls_path, "a") as f:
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
        with open(os.path.join(state, "fake_archive.json"), "w") as f:
            json.dump(cfg, f)

    def err(rc, code):
        sys.stderr.write(json.dumps({"error": {"code": code}}) + "\\n")
        sys.exit(rc)

    if args == ["plan", args[1]] if len(args) == 2 and args[0] == "plan" else False:
        cls = args[1]
        if cls in cfg.get("sleep_plan", {}):
            def _h(sig, _):
                with open(os.path.join(state, "got_term"), "w") as f:
                    f.write(str(sig))
                sys.exit(143)
            signal.signal(signal.SIGTERM, _h)
            time.sleep(cfg["sleep_plan"][cls])
        if cls in cfg.get("busy_classes", []):
            err(2, "busy")
        if cls in cfg.get("fail_plan", []):
            err(3, "plan_boom")
        q = cfg.get("uploads", {}).get(cls, [])
        print(json.dumps({"class": cls, "files": 1 if q else 0, "bytes": q[0]["bytes"] if q else 0}))
    elif len(args) == 2 and args[0] == "upload":
        cls = args[1]
        if cls in cfg.get("busy_classes", []):
            err(2, "busy")
        if cls in cfg.get("fail_upload", []):
            err(3, "stream_failed")
        q = cfg.get("uploads", {}).get(cls, [])
        if not q:
            if cfg.get("nothing_exit2"):
                err(2, "nothing_to_archive")
            print(json.dumps({"state": "nothing_selected"}))
            sys.exit(0)
        rec = q.pop(0)
        save_cfg()
        append_log(rec)
        print(json.dumps(rec))
    elif len(args) == 3 and args[:2] == ["upload", "--verify"]:
        rid = args[2]
        if rid in cfg.get("fail_verify", []):
            err(3, "readback_mismatch")
        rec = dict(read_log()[rid], state="verified", remote_id="r-" + rid)
        append_log(rec)
        print(json.dumps(rec))
    elif len(args) == 2 and args[0] == "prove":
        rid = args[1]
        if rid in cfg.get("fail_prove", []):
            err(3, "restore_mismatch")
        rec = dict(read_log()[rid], state="restorable")
        append_log(rec)
        print(json.dumps(rec))
    elif len(args) >= 2 and args[0] == "prune":
        rid = args[1]
        if rid in cfg.get("fail_prune", []):
            err(3, "delete_failed")
        rec = dict(read_log()[rid], state="pruned", bytes_freed=read_log()[rid].get("bytes", 0))
        append_log(rec)
        if cfg.get("stop_after_prune") == rid:
            open(os.path.join(state, "STOP"), "w").close()
        if cfg.get("revoke_after_prune") == rid:
            ont_p = os.path.join(state, "fake_ont.json")
            oc = json.load(open(ont_p))
            for p in oc.get("policies", []):
                p["head"]["properties"]["status"] = "revoked"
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
        sys.stdout.write("not json")
        sys.exit(0)
    if args == ["search"]:
        if body.get("object_type") == "standing_prune_policy":
            print(json.dumps({"status": "ok", "result": {"objects": cfg.get("policies", [])}}))
        else:
            print(json.dumps({"status": "ok", "result": {"objects": []}}))
    elif len(args) == 2 and args[0] == "fn" and args[1] == "sql_auto_prune_gate_ok":
        wt = body["parameters"]["archive_word_target"]
        ans = cfg.get("gate_answers", {}).get(wt, cfg.get("default_gate", "policy_not_enforced"))
        print(json.dumps({"status": "ok", "function": "sql_auto_prune_gate_ok", "answer": ans}))
    elif args[:2] == ["action", "apply"]:
        print(json.dumps({"status": "ok", "result": {"outcome": "applied", "edits": []}}))
    else:
        print(json.dumps({"status": "refused", "code": "unknown_cmd"}))
""")


def make_policy(key="pol-v3-1", mode="dry_run", status="active", expires_at="2027-02-20T00:00:00Z", classes=None):
    if classes is None:
        classes = [
            "evals-gt7d", "units-closed-gt7d", "agy-sessions", "session-records",
            "corpus-releases-old", "deliver-reviews-gt7d", "task-dirs",
        ]
    return {
        "id": {"object_type": "standing_prune_policy", "native_key": key},
        "head": {
            "properties": {
                "policy_id": key,
                "status": status,
                "mode": mode,
                "verification_profile": "v3_host_restore",
                "expires_at": expires_at,
                "classes": classes,
            }
        },
    }


def make_rec(rid, cls, state="verified", size=100_000_000, units=2):
    return {
        "id": rid,
        "class": cls,
        "state": state,
        "bytes": size,
        "sessions": units,
        "files": units,
        "cutoff": "2026-12-24T00:00:00Z",
        "remote": f"gdrive-lifecycle:vps-{cls}-enc/{rid}.tar.zst.gpg",
    }


class ApAutoPruneTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.state = Path(self.tmp.name) / "state"
        self.state.mkdir(mode=0o700)
        self.cfg_path = Path(self.tmp.name) / "backup.json"
        self.cfg_path.write_text(json.dumps({"remote": "gdrive-lifecycle:test"}), encoding="utf-8")
        self.fake_arch = Path(self.tmp.name) / "fake-archive"
        self.fake_arch.write_text(FAKE_ARCHIVE, encoding="utf-8")
        self.fake_arch.chmod(0o755)
        self.fake_ont = Path(self.tmp.name) / "fake-ont"
        self.fake_ont.write_text(FAKE_ONT, encoding="utf-8")
        self.fake_ont.chmod(0o755)
        self.set_archive_cfg({})
        self.set_ont_cfg({"policies": [make_policy()]})

    def tearDown(self):
        self.tmp.cleanup()

    def set_archive_cfg(self, data):
        (self.state / "fake_archive.json").write_text(json.dumps(data), encoding="utf-8")

    def set_ont_cfg(self, data):
        (self.state / "fake_ont.json").write_text(json.dumps(data), encoding="utf-8")

    def seed_log(self, recs):
        (self.state / "log.jsonl").write_text(
            "".join(json.dumps(r) + "\n" for r in recs), encoding="utf-8"
        )

    def run_runner(self, free_bytes=10_000_000_000, now_iso=NOW_ISO, extra=()):
        env = dict(os.environ)
        env["AP_ARCHIVE_STATE"] = str(self.state)
        env["AP_BACKUP_CONFIG"] = str(self.cfg_path)
        env["AP_ARCHIVE_NOW"] = now_iso
        cmd = [
            sys.executable, "-I", "-B", str(RUNNER),
            "--state", str(self.state),
            "--config", str(self.cfg_path),
            "--ap-archive", str(self.fake_arch),
            "--ont", str(self.fake_ont),
            "--free-bytes", str(free_bytes),
            "--load-wait", "0.2",
            "--load-poll", "0.05",
            *extra,
        ]
        res = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=15)
        self.assertEqual(res.returncode, 0, f"stderr={res.stderr} stdout={res.stdout}")
        return json.loads(res.stdout.strip().splitlines()[-1])

    def archive_calls(self):
        p = self.state / "archive_calls.jsonl"
        return [json.loads(l) for l in p.read_text().splitlines()] if p.exists() else []

    def ont_calls(self):
        p = self.state / "ont_calls.jsonl"
        return [json.loads(l) for l in p.read_text().splitlines()] if p.exists() else []

    def passes(self):
        return [
            c["body"] for c in self.ont_calls()
            if c["args"][:2] == ["action", "apply"] and c["body"].get("action_type") == "record_service_pass"
        ]

    def cards(self):
        p = self.state / "cards.jsonl"
        return [json.loads(l) for l in p.read_text().splitlines()] if p.exists() else []

    # spec: specs/ap/archive.md#R52
    def test_lock_busy_exits_without_touching_status(self):
        lock_file = self.state / "auto-prune.lock"
        fd = os.open(lock_file, os.O_CREAT | os.O_RDWR, 0o600)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            out = self.run_runner()
            self.assertEqual(out["status"], "busy")
            self.assertFalse((self.state / "auto-prune-last.json").exists())
        finally:
            os.close(fd)

    # spec: specs/ap/archive.md#R52
    def test_stop_file_and_enough_room(self):
        (self.state / "STOP").write_text("", encoding="utf-8")
        out = self.run_runner(free_bytes=5_000_000_000)
        self.assertEqual((out["status"], out["reason"]), ("ok", "stopped"))
        self.assertEqual(self.archive_calls(), [])
        self.assertEqual(self.passes()[-1]["parameters"]["outcome"], "ok")
        self.assertEqual(stat.S_IMODE((self.state / "auto-prune-last.json").stat().st_mode), 0o600)

        (self.state / "STOP").unlink()
        out2 = self.run_runner(free_bytes=60_000_000_000)
        self.assertEqual((out2["status"], out2["reason"]), ("ok", "enough_room"))
        self.assertEqual(self.archive_calls(), [])

    # spec: specs/ap/archive.md#R53
    def test_no_policy_still_uploads_and_proves_without_pruning(self):
        for cfg in ({"policies": []}, {"policies": [make_policy("p1"), make_policy("p2")]}, {"unreadable": True}):
            with self.subTest(cfg=cfg):
                (self.state / "archive_calls.jsonl").unlink(missing_ok=True)
                self.set_ont_cfg(cfg)
                self.seed_log([make_rec("a1", "evals-gt7d", state="restorable")])
                self.set_archive_cfg({"uploads": {"evals-gt7d": [make_rec("a2", "evals-gt7d", state="verified")]}})
                out = self.run_runner()
                self.assertEqual(out["reason"], "no_policy")
                calls = self.archive_calls()
                self.assertFalse(any(c[0] == "prune" for c in calls))
                self.assertTrue(any(c[:2] == ["prove", "a2"] for c in calls))

    # spec: specs/ap/archive.md#R53
    def test_dry_run_asks_gate_and_never_prunes(self):
        self.seed_log([make_rec("r1", "evals-gt7d", state="restorable", size=500)])
        out = self.run_runner()
        self.assertEqual(out["status"], "ok")
        self.assertFalse(any(c[0] == "prune" for c in self.archive_calls()))
        self.assertEqual(out["classes"]["evals-gt7d"]["dry_run_eligible"], 1)
        m = self.passes()[-1]["parameters"]["members"][0]
        self.assertEqual((m["member"], m["member_result"], m["reason_code"]), ("pol-v3-1", "ok", "dry_run_eligible"))

    # spec: specs/ap/archive.md#R53
    def test_policy_ends_soon_marks_degraded(self):
        self.set_ont_cfg({"policies": [make_policy(expires_at="2027-01-05T00:00:00Z")]})
        out = self.run_runner()
        self.assertEqual(out["status"], "degraded")
        self.assertEqual(out["reason"], "policy_ends_soon")
        members = self.passes()[-1]["parameters"]["members"]
        self.assertTrue(any(m["reason_code"] == "policy_ends_soon" and m["member_result"] == "failed" for m in members))

    # spec: specs/ap/archive.md#R54
    def test_open_records_resume_between_prove_and_prune_and_multi_upload(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([
            make_rec("u1", "evals-gt7d", state="uploaded"),
            make_rec("r1", "session-records", state="restorable", size=2_000_000_000),
        ])
        self.set_archive_cfg({
            "nothing_exit2": True,
            "uploads": {
                "agy-sessions": [
                    make_rec("g1", "agy-sessions", state="verified", size=1_000_000_000),
                    make_rec("g2", "agy-sessions", state="verified", size=1_000_000_000),
                ]
            },
        })
        # Pre-seed a card so this is NOT the first enforced pass
        (self.state / "cards.jsonl").write_text(json.dumps({"id": "old", "policy": "pol-v3-1"}) + "\n")
        out = self.run_runner()
        self.assertEqual(out["status"], "ok")
        self.assertEqual(out["classes"]["evals-gt7d"]["verified"], 1)
        self.assertEqual(out["classes"]["evals-gt7d"]["proved"], 1)
        self.assertEqual(out["classes"]["evals-gt7d"]["pruned"], 1)
        self.assertEqual(out["classes"]["agy-sessions"]["uploaded"], 2)
        self.assertEqual(out["classes"]["agy-sessions"]["pruned"], 2)
        self.assertEqual(out["classes"]["session-records"]["pruned"], 1)
        self.assertEqual(stat.S_IMODE((self.state / "cards.jsonl").stat().st_mode), 0o600)
        self.assertEqual(len(self.cards()), 5)

    # spec: specs/ap/archive.md#R55
    def test_class_failure_and_busy_skip_continue_other_classes(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.set_archive_cfg({
            "fail_plan": ["evals-gt7d"],
            "busy_classes": ["units-closed-gt7d"],
            "uploads": {"agy-sessions": [make_rec("g1", "agy-sessions", state="verified", size=2_000_000_000)]},
        })
        out = self.run_runner()
        self.assertEqual(out["status"], "degraded")
        self.assertEqual(out["classes"]["evals-gt7d"]["error"], "plan_boom")
        self.assertTrue(out["classes"]["units-closed-gt7d"]["skipped_busy"])
        self.assertIsNone(out["classes"]["units-closed-gt7d"]["error"])
        self.assertEqual(out["classes"]["agy-sessions"]["pruned"], 1)
        members = self.passes()[-1]["parameters"]["members"]
        self.assertTrue(any(m["member"] == "class:evals-gt7d" and m["member_result"] == "failed" for m in members))
        self.assertFalse(any(m["member"] == "class:units-closed-gt7d" for m in members))

    # spec: specs/ap/archive.md#R55
    def test_first_enforced_pass_prunes_at_most_one_per_class(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([
            make_rec("e1", "evals-gt7d", state="restorable", size=1_500_000_000),
            make_rec("e2", "evals-gt7d", state="restorable", size=1_500_000_000),
        ])
        out1 = self.run_runner()
        self.assertEqual(out1["classes"]["evals-gt7d"]["pruned"], 1)
        out2 = self.run_runner()
        self.assertEqual(out2["classes"]["evals-gt7d"]["pruned"], 1)
        self.assertEqual(len(self.cards()), 2)

    # spec: specs/ap/archive.md#R55
    def test_policy_revoked_and_stop_between_two_archives(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        (self.state / "cards.jsonl").write_text(json.dumps({"id": "old", "policy": "pol-v3-1"}) + "\n")
        self.seed_log([
            make_rec("e1", "evals-gt7d", state="restorable", size=100),
            make_rec("e2", "evals-gt7d", state="restorable", size=100),
        ])
        self.set_archive_cfg({"revoke_after_prune": "e1"})
        out = self.run_runner()
        self.assertEqual(out["classes"]["evals-gt7d"]["pruned"], 1)
        pruned_ids = [c[1] for c in self.archive_calls() if c[0] == "prune"]
        self.assertEqual(pruned_ids, ["e1"])

        (self.state / "archive_calls.jsonl").unlink(missing_ok=True)
        (self.state / "auto-prune-last.json").unlink(missing_ok=True)
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([
            make_rec("e3", "evals-gt7d", state="restorable", size=100),
            make_rec("e4", "evals-gt7d", state="restorable", size=100),
        ])
        self.set_archive_cfg({"stop_after_prune": "e3"})
        out2 = self.run_runner()
        self.assertEqual(out2["reason"], "stopped")
        self.assertEqual([c[1] for c in self.archive_calls() if c[0] == "prune"], ["e3"])

    # spec: specs/ap/archive.md#R56
    def test_backoff_after_low_yield_enforced_pass(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([make_rec("e1", "evals-gt7d", state="restorable", size=100_000_000)])
        out1 = self.run_runner(free_bytes=10_000_000_000, now_iso="2026-12-26T08:00:00Z")
        self.assertIsNotNone(out1["backoff_until"])
        b_until = out1["backoff_until"]

        (self.state / "archive_calls.jsonl").unlink(missing_ok=True)
        out2 = self.run_runner(free_bytes=10_000_000_000, now_iso="2026-12-26T10:00:00Z")
        self.assertEqual(out2["reason"], "backed_off")
        self.assertEqual(out2["backoff_until"], b_until)
        self.assertEqual(self.archive_calls(), [])

        out3 = self.run_runner(free_bytes=10_000_000_000, now_iso="2026-12-27T08:01:00Z")
        self.assertNotEqual(out3["reason"], "backed_off")

    # spec: specs/ap/archive.md#R54
    def test_sigterm_forwards_to_child_process_group(self):
        self.set_archive_cfg({"sleep_plan": {"evals-gt7d": 10}})
        env = dict(os.environ, AP_ARCHIVE_STATE=str(self.state), AP_BACKUP_CONFIG=str(self.cfg_path))
        proc = subprocess.Popen(
            [
                sys.executable, "-I", "-B", str(RUNNER),
                "--state", str(self.state), "--config", str(self.cfg_path),
                "--ap-archive", str(self.fake_arch), "--ont", str(self.fake_ont),
                "--free-bytes", "10000000000", "--term-grace", "2",
            ],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        deadline = time.monotonic() + 5.0
        while not (self.state / "archive_calls.jsonl").exists() and time.monotonic() < deadline:
            time.sleep(0.05)
        proc.send_signal(signal.SIGTERM)
        proc.communicate(timeout=5)
        self.assertTrue((self.state / "got_term").exists())

    # spec: specs/ap/archive.md#R54
    def test_host_busy_wait_ends_pass_without_upload(self):
        import importlib.machinery, importlib.util
        loader = importlib.machinery.SourceFileLoader("ap_auto_prune_mod", str(RUNNER))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)
        fd = mod.open_state_dir(str(self.state))
        try:
            with mock.patch.object(os, "getloadavg", return_value=(999.0, 0.0, 0.0)):
                self.assertEqual(mod.wait_for_host_room(0.05, 0.02, fd), "host_busy")
        finally:
            os.close(fd)

    # spec: specs/ap/archive.md#R52
    def test_systemd_unit_and_timer_contract(self):
        svc = (DEPLOY / "ap-disk-auto-prune.service").read_text(encoding="utf-8")
        tmr = (DEPLOY / "ap-disk-auto-prune.timer").read_text(encoding="utf-8")
        for needle in (
            "Slice=agents.slice",
            "Nice=19",
            "IOSchedulingClass=idle",
            "MemoryHigh=1200M",
            "MemoryMax=1800M",
            "TimeoutStartSec=5400",
            "Environment=ONT_ROLE=prune_runner",
            "ProtectSystem=full",
        ):
            self.assertIn(needle, svc)
        self.assertNotIn("night.slice", svc)
        self.assertNotIn("OOMPolicy=continue", svc)
        self.assertIn("RandomizedDelaySec=5m", tmr)
        self.assertIn("Persistent=true", tmr)
        self.assertIn("00/2:", tmr)


if __name__ == "__main__":
    unittest.main()
