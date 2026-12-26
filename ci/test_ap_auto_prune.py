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
        if rid in cfg.get("sleep_prove", {}):
            def _hp(sig, _):
                with open(os.path.join(state, "got_term"), "w") as f:
                    f.write(str(sig))
                sys.exit(143)
            signal.signal(signal.SIGTERM, _hp)
            time.sleep(cfg["sleep_prove"][rid])
        if rid in cfg.get("busy_prove", []):
            err(2, "busy")
        if rid in cfg.get("fail_prove", []):
            err(3, "restore_mismatch")
        rec = dict(read_log()[rid], state="restorable")
        append_log(rec)
        print(json.dumps(rec))
    elif len(args) >= 2 and args[0] == "prune":
        rid = args[1]
        if rid in cfg.get("busy_prune", []):
            err(2, "busy")
        if rid in cfg.get("stop_prune", {}):
            err(cfg["stop_prune"][rid], "stopped")
        if rid in cfg.get("policy_prune", {}):
            rc_p, code_p = cfg["policy_prune"][rid]
            err(rc_p, code_p)
        if rid in cfg.get("fail_prune", []):
            err(3, "delete_failed")
        cur = read_log()[rid]
        if rid in cfg.get("cut_partial_prune", {}):
            bf_cut, rem_bytes = cfg["cut_partial_prune"][rid]
            prev = cur.get("bytes_freed") if isinstance(cur.get("bytes_freed"), int) and not isinstance(cur.get("bytes_freed"), bool) else 0
            rec = dict(cur, state="restorable", bytes_freed=prev + bf_cut)
            append_log(rec)
            cfg["cut_partial_prune"].pop(rid)
            cfg.setdefault("prune_bytes_after_cut", {})[rid] = (prev + bf_cut, rem_bytes)
            save_cfg()
            err(3, "stopped")
        elif rid in cfg.get("fail_after_pruned", {}):
            pol_key = args[args.index("--policy") + 1] if "--policy" in args else ""
            rec = dict(cur, state="pruned", prune_policy_id=pol_key, bytes_freed=cfg["fail_after_pruned"][rid])
            append_log(rec)
            err(3, "policy_apply_refused")
        elif rid in cfg.get("prune_bytes_after_cut", {}):
            prev_bf, rem_bytes = cfg["prune_bytes_after_cut"].pop(rid)
            save_cfg()
            rec = dict(cur, state="pruned", bytes_freed=prev_bf + rem_bytes)
        elif rid in cfg.get("prune_zero_freed", []):
            rec = dict(cur, state="pruned", bytes_freed=0)
        elif rid in cfg.get("prune_stay_restorable", []):
            rec = dict(cur, state="restorable", bytes_freed=0)
        else:
            rec = dict(cur, state="pruned", bytes_freed=cur.get("bytes", 0))
        append_log(rec)
        if cfg.get("stop_after_prune") == rid:
            open(os.path.join(state, "STOP"), "w").close()
        if cfg.get("revoke_after_prune") == rid:
            ont_p = os.path.join(state, "fake_ont.json")
            oc = json.load(open(ont_p))
            for p in oc.get("policies", []):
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
        sys.stdout.write("not json")
        sys.exit(0)
    if args == ["search"]:
        if body.get("object_type") == "standing_prune_policy":
            print(json.dumps({"status": "ok", "result": {"objects": cfg.get("policies", []), "continuation": None}}))
        else:
            print(json.dumps({"status": "ok", "result": {"objects": [], "continuation": None}}))
    elif len(args) == 2 and args[0] == "fn" and args[1] == "sql_auto_prune_gate_ok":
        if cfg.get("gate_error"):
            print(json.dumps({"error": {"code": cfg["gate_error"]}}))
            sys.exit(2)
        wt = body["parameters"]["archive_word_target"]
        ans = cfg.get("gate_answers", {}).get(wt, cfg.get("default_gate", "policy_not_enforced"))
        print(json.dumps({"answer": ans, "domain": "work", "elapsed_ms": 93, "function": "sql_auto_prune_gate_ok"}))
    elif args[:2] == ["action", "apply"]:
        if cfg.get("record_pass_unreadable"):
            sys.stdout.write("not json")
            sys.exit(0)
        if cfg.get("record_pass_error"):
            print(json.dumps({"error": {"code": cfg["record_pass_error"]}}))
            sys.exit(2)
        if cfg.get("record_pass_refused"):
            print(json.dumps({"status": "refused", "code": cfg["record_pass_refused"]}))
            sys.exit(2)
        outcome = cfg.get("record_pass_outcome", "applied")
        print(json.dumps({"status": "ok", "result": {"outcome": outcome, "request_id": body.get("request_id"), "items": [], "actor_trust": "local"}}))
    else:
        print(json.dumps({"status": "refused", "code": "unknown_cmd"}))
        sys.exit(2)
""")


def make_policy(key="pol-v3-1", mode="dry_run", status="active", expires_at="2027-02-20T00:00:00Z", classes=None):
    if classes is None:
        classes = [
            "evals-gt7d", "units-closed-gt7d", "agy-sessions", "session-records",
            "corpus-releases-old", "deliver-reviews-gt7d", "task-dirs",
        ]
    def v(val):
        return {"kind": "value", "value": val}
    return {
        "id": {
            "namespace": {"instance": "vps://palantirkc", "account": "root"},
            "native_key": key,
            "object_type": "standing_prune_policy",
        },
        "head": {
            "fields": {
                "status": v(status),
                "mode": v(mode),
                "verification_profile": v("v3_host_restore"),
                "expires_at": v(expires_at),
                "classes": v(classes),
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

    def run_runner(self, free_bytes=10_000_000_000, now_iso=NOW_ISO, extra=(), expect_rc=0):
        env = dict(os.environ)
        env["AP_ARCHIVE_STATE"] = str(self.state)
        env["AP_BACKUP_CONFIG"] = str(self.cfg_path)
        env["AP_ARCHIVE_NOW"] = now_iso
        env["AP_AUTO_PRUNE_CPU_SAMPLE_SECONDS"] = "0"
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
        self.assertEqual(res.returncode, expect_rc, f"stderr={res.stderr} stdout={res.stdout}")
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
        out2 = self.run_runner(free_bytes=30_000_000_000)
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
                unreadable = bool(cfg.get("unreadable"))
                out = self.run_runner(expect_rc=1 if unreadable else 0)
                self.assertEqual(out["reason"], "no_policy")
                self.assertIs(out["pass_recorded"], not unreadable)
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
        (self.state / "cards.jsonl").write_text(json.dumps({"id": "old", "policy": "pol-v3-1", "bytes": 0}) + "\n")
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
        (self.state / "cards.jsonl").write_text(json.dumps({"id": "old", "policy": "pol-v3-1", "bytes": 0}) + "\n")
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
    def test_first_enforced_pass_sets_no_backoff(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([make_rec("e1", "evals-gt7d", state="restorable", size=100_000_000)])
        out = self.run_runner(free_bytes=10_000_000_000, now_iso="2026-12-26T08:00:00Z")
        self.assertIsNone(out["backoff_until"])

    # spec: specs/ap/archive.md#R56
    def test_backoff_after_low_yield_enforced_pass(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        (self.state / "cards.jsonl").write_text(json.dumps({"id": "old", "policy": "pol-v3-1", "bytes": 0}) + "\n")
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

    # spec: specs/ap/archive.md#R53
    def test_real_ont_shapes_and_no_legacy_head_guesses(self):
        legacy = {
            "id": {"object_type": "standing_prune_policy", "native_key": "legacy-key"},
            "head": {"properties": {"policy_id": "legacy-key", "status": "active", "mode": "dry_run",
                                    "verification_profile": "v3_host_restore", "expires_at": "2027-02-20T00:00:00Z",
                                    "classes": ["evals-gt7d"]}},
        }
        self.set_ont_cfg({"policies": [legacy]})
        self.seed_log([make_rec("l1", "evals-gt7d", state="restorable", size=500)])
        out = self.run_runner()
        self.assertEqual(out["reason"], "no_policy")
        self.assertIsNone(out["policy"])

        self.set_ont_cfg({"policies": [make_policy(key="real-pol-1", mode="dry_run")], "gate_error": "not_granted"})
        out2 = self.run_runner()
        self.assertEqual(out2["policy"]["key"], "real-pol-1")
        self.assertEqual(out2["classes"]["evals-gt7d"]["error"], "gate_unreadable")

    # spec: specs/ap/archive.md#R55
    def test_prune_zero_bytes_freed_counts_as_zero(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        (self.state / "cards.jsonl").write_text(json.dumps({"id": "old", "policy": "pol-v3-1", "bytes": 0}) + "\n")
        self.seed_log([make_rec("z1", "evals-gt7d", state="restorable", size=2_000_000_000)])
        self.set_archive_cfg({"prune_zero_freed": ["z1"]})
        out = self.run_runner()
        self.assertEqual(out["freed_bytes"], 0)
        self.assertEqual(self.cards()[-1]["bytes"], 0)

    # spec: specs/ap/archive.md#R55
    def test_prune_stopped_and_policy_codes_end_pass_without_class_failure(self):
        for case, code, rc_exit, want_reason in (
            ("stop_prune", "stopped", 2, "stopped"),
            ("stop_prune", "stopped", 3, "stopped"),
            ("policy_prune", "policy_revoked", 2, "policy_changed"),
            ("policy_prune", "policy_expired", 3, "policy_changed"),
        ):
            with self.subTest(case=case, code=code, rc_exit=rc_exit):
                (self.state / "auto-prune-last.json").unlink(missing_ok=True)
                self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
                (self.state / "cards.jsonl").write_text(json.dumps({"id": "old", "policy": "pol-v3-1", "bytes": 0}) + "\n")
                self.seed_log([make_rec("p1", "evals-gt7d", state="restorable", size=100)])
                val = rc_exit if case == "stop_prune" else [rc_exit, code]
                self.set_archive_cfg({case: {"p1": val}})
                out = self.run_runner()
                self.assertEqual((out["status"], out["reason"]), ("ok", want_reason))
                self.assertIsNone(out["classes"]["evals-gt7d"]["error"])
                self.assertIsNone(out["backoff_until"])
                members = self.passes()[-1]["parameters"]["members"]
                self.assertFalse(any(m["member"].startswith("class:") for m in members))

    # spec: specs/ap/archive.md#R56
    def test_record_pass_failure_sets_pass_recorded_false_and_exits_one(self):
        for cfg in ({"record_pass_refused": "not_granted"}, {"record_pass_error": "boom"}, {"record_pass_unreadable": True}):
            with self.subTest(cfg=cfg):
                self.set_ont_cfg(dict({"policies": [make_policy()]}, **cfg))
                out = self.run_runner(expect_rc=1)
                self.assertIs(out["pass_recorded"], False)
                saved = json.loads((self.state / "auto-prune-last.json").read_text(encoding="utf-8"))
                self.assertIs(saved["pass_recorded"], False)

        self.set_ont_cfg({"policies": [make_policy()], "record_pass_outcome": "already_applied"})
        out_ok = self.run_runner(expect_rc=0)
        self.assertIs(out_ok["pass_recorded"], True)

    # spec: specs/ap/archive.md#R55
    def test_record_staying_restorable_not_pruned_twice_in_same_pass(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        (self.state / "cards.jsonl").write_text(json.dumps({"id": "old", "policy": "pol-v3-1", "bytes": 0}) + "\n")
        self.seed_log([make_rec("k1", "evals-gt7d", state="restorable", size=100_000_000)])
        self.set_archive_cfg({
            "prune_stay_restorable": ["k1"],
            "uploads": {"evals-gt7d": [make_rec("k1", "evals-gt7d", state="restorable", size=100_000_000)]},
        })
        self.run_runner()
        prune_calls = [c for c in self.archive_calls() if c[:2] == ["prune", "k1"]]
        self.assertEqual(len(prune_calls), 1)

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
        import importlib.machinery, importlib.util, threading
        loader = importlib.machinery.SourceFileLoader("ap_auto_prune_mod", str(RUNNER))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)
        stat_file = self.state / "proc_stat"
        fd = mod.open_state_dir(str(self.state))

        def write_pair(s1, s2):
            stat_file.write_text(f"cpu  {s1}\n", encoding="utf-8")
            t = threading.Timer(0.01, lambda: stat_file.write_text(f"cpu  {s2}\n", encoding="utf-8"))
            t.start()
            return t

        try:
            with mock.patch.object(os, "getloadavg", return_value=(999.0, 0.0, 0.0)), \
                 mock.patch.object(mod, "PROC_STAT_PATH", str(stat_file)), \
                 mock.patch.object(mod, "CPU_SAMPLE_SECONDS", 0.03), \
                 mock.patch.object(mod, "mem_available_bytes", return_value=4_000_000_000):
                # High load average, 60% busy + 40% idle -> ok
                t = write_pair("100 0 0 100 0 0 0 0", "160 0 0 140 0 0 0 0")
                self.assertEqual(mod.wait_for_host_room(0.08, 0.01, fd), "ok")
                t.join()
                # 50% user + 50% nice -> 50% busy (nice excluded) -> ok
                t = write_pair("100 100 0 0 0 0 0 0", "150 150 0 0 0 0 0 0")
                self.assertEqual(mod.wait_for_host_room(0.08, 0.01, fd), "ok")
                t.join()
                # 50% user + 50% iowait -> 50% busy (iowait excluded) -> ok
                t = write_pair("100 0 0 0 100 0 0 0", "150 0 0 0 150 0 0 0")
                self.assertEqual(mod.wait_for_host_room(0.08, 0.01, fd), "ok")
                t.join()
                # 98% user + 2% idle -> host_busy
                stat_file.write_text("cpu  100 0 0 100 0 0 0 0\n", encoding="utf-8")
                seq = iter(["cpu  100 0 0 100 0 0 0 0\n", "cpu  198 0 0 102 0 0 0 0\n",
                            "cpu  198 0 0 102 0 0 0 0\n", "cpu  296 0 0 104 0 0 0 0\n",
                            "cpu  296 0 0 104 0 0 0 0\n", "cpu  394 0 0 106 0 0 0 0\n"])
                with mock.patch.object(mod, "read_proc_stat", side_effect=lambda _p: (lambda v: (sum(v), sum(v) - v[1] - v[3] - v[4]))([int(x) for x in next(seq).split()[1:9]])):
                    self.assertEqual(mod.wait_for_host_room(0.05, 0.02, fd), "host_busy")
            # Low memory still waits -> host_busy
            with mock.patch.object(mod, "mem_available_bytes", return_value=100_000_000):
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

    # spec: specs/ap/archive.md#R54
    def test_pg_dumps_verified_proved_without_prune_or_gate(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([make_rec("pg-dumps-old-older-2d-20261224T000000Z-11111111", "pg-dumps-old", state="verified")])
        out = self.run_runner()
        calls = self.archive_calls()
        dump_calls = [c for c in calls if "pg-dumps-old" in " ".join(c)]
        self.assertEqual(dump_calls, [["prove", "pg-dumps-old-older-2d-20261224T000000Z-11111111"]])
        self.assertFalse(any(c[0] == "prune" for c in calls))
        self.assertFalse(any(c["args"][:2] == ["fn", "sql_auto_prune_gate_ok"] for c in self.ont_calls()))
        self.assertEqual(out["classes"]["pg-dumps-old"]["proved"], 1)
        self.assertEqual(out["classes"]["pg-dumps-old"]["pruned"], 0)

    # spec: specs/ap/archive.md#R54
    def test_pg_dumps_uploaded_verified_then_proved(self):
        rid = "pg-dumps-old-older-2d-20261224T000000Z-22222222"
        self.seed_log([make_rec(rid, "pg-dumps-old", state="uploaded")])
        out = self.run_runner()
        dump_calls = [c for c in self.archive_calls() if rid in c or "pg-dumps-old" in c]
        self.assertEqual(dump_calls, [["upload", "--verify", rid], ["prove", rid]])
        self.assertEqual(out["classes"]["pg-dumps-old"]["verified"], 1)
        self.assertEqual(out["classes"]["pg-dumps-old"]["proved"], 1)

    # spec: specs/ap/archive.md#R54
    def test_pg_dumps_two_verified_proves_newest_then_next_pass(self):
        old_rid = "pg-dumps-old-older-2d-20261223T000000Z-aaaaaaaa"
        new_rid = "pg-dumps-old-older-2d-20261224T000000Z-bbbbbbbb"
        self.seed_log([
            dict(make_rec(old_rid, "pg-dumps-old", state="verified"), cutoff="2026-12-23T00:00:00Z"),
            dict(make_rec(new_rid, "pg-dumps-old", state="verified"), cutoff="2026-12-24T00:00:00Z"),
        ])
        out1 = self.run_runner()
        prove1 = [c for c in self.archive_calls() if c[0] == "prove"]
        self.assertEqual(prove1, [["prove", new_rid]])
        self.assertEqual(out1["classes"]["pg-dumps-old"]["proved"], 1)

        (self.state / "archive_calls.jsonl").unlink(missing_ok=True)
        out2 = self.run_runner()
        prove2 = [c for c in self.archive_calls() if c[0] == "prove"]
        self.assertEqual(prove2, [["prove", old_rid]])
        self.assertEqual(out2["classes"]["pg-dumps-old"]["proved"], 1)

    # spec: specs/ap/archive.md#R54
    def test_pg_dumps_restorable_closed_abandoned_noop(self):
        self.seed_log([
            make_rec("pg-dumps-old-r", "pg-dumps-old", state="restorable"),
            make_rec("pg-dumps-old-c", "pg-dumps-old", state="closed"),
            make_rec("pg-dumps-old-a", "pg-dumps-old", state="abandoned"),
        ])
        out = self.run_runner()
        self.assertEqual(out["status"], "ok")
        dump_calls = [c for c in self.archive_calls() if "pg-dumps-old" in " ".join(c)]
        self.assertEqual(dump_calls, [])

    # spec: specs/ap/archive.md#R54
    def test_pg_dumps_no_record_noop_ok(self):
        out = self.run_runner()
        self.assertEqual(out["status"], "ok")
        dump_calls = [c for c in self.archive_calls() if "pg-dumps-old" in " ".join(c)]
        self.assertEqual(dump_calls, [])

    # spec: specs/ap/archive.md#R52
    def test_pg_dumps_enough_room_still_proves(self):
        rid = "pg-dumps-old-older-2d-20261224T000000Z-33333333"
        self.seed_log([make_rec(rid, "pg-dumps-old", state="verified")])
        out = self.run_runner(free_bytes=30_000_000_000)
        self.assertEqual((out["status"], out["reason"]), ("ok", "enough_room"))
        self.assertEqual(self.archive_calls(), [["prove", rid]])
        self.assertEqual(out["classes"]["pg-dumps-old"]["proved"], 1)

    # spec: specs/ap/archive.md#R52
    def test_pg_dumps_stop_prevents_prove(self):
        rid = "pg-dumps-old-older-2d-20261224T000000Z-44444444"
        self.seed_log([make_rec(rid, "pg-dumps-old", state="verified")])
        (self.state / "STOP").write_text("", encoding="utf-8")
        out = self.run_runner(free_bytes=30_000_000_000)
        self.assertEqual((out["status"], out["reason"]), ("ok", "stopped"))
        self.assertEqual(self.archive_calls(), [])

    # spec: specs/ap/archive.md#R53
    def test_pg_dumps_no_policy_still_proves(self):
        rid = "pg-dumps-old-older-2d-20261224T000000Z-55555555"
        self.set_ont_cfg({"policies": []})
        self.seed_log([make_rec(rid, "pg-dumps-old", state="verified")])
        out = self.run_runner()
        self.assertEqual((out["status"], out["reason"]), ("ok", "no_policy"))
        calls = self.archive_calls()
        self.assertEqual([c for c in calls if "pg-dumps-old" in " ".join(c)], [["prove", rid]])
        self.assertFalse(any(c[0] == "prune" for c in calls))

    # spec: specs/ap/archive.md#R55
    def test_pg_dumps_prove_busy_skips_without_failing(self):
        rid = "pg-dumps-old-older-2d-20261224T000000Z-66666666"
        self.seed_log([make_rec(rid, "pg-dumps-old", state="verified")])
        self.set_archive_cfg({"busy_prove": [rid]})
        out = self.run_runner()
        self.assertEqual(out["status"], "ok")
        self.assertTrue(out["classes"]["pg-dumps-old"]["skipped_busy"])
        self.assertIsNone(out["classes"]["pg-dumps-old"]["error"])
        members = self.passes()[-1]["parameters"]["members"]
        self.assertFalse(any(m["member"] == "class:pg-dumps-old" for m in members))

    # spec: specs/ap/archive.md#R55
    def test_pg_dumps_prove_failure_reports_class_member_and_keeps_seven_classes(self):
        rid = "pg-dumps-old-older-2d-20261224T000000Z-77777777"
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        (self.state / "cards.jsonl").write_text(json.dumps({"id": "old", "policy": "pol-v3-1", "bytes": 0}) + "\n")
        self.seed_log([
            make_rec("e1", "evals-gt7d", state="restorable", size=1_500_000_000),
            make_rec(rid, "pg-dumps-old", state="verified"),
        ])
        self.set_archive_cfg({"fail_prove": [rid]})
        out = self.run_runner()
        self.assertEqual(out["status"], "degraded")
        self.assertEqual(out["classes"]["evals-gt7d"]["pruned"], 1)
        self.assertEqual(out["classes"]["pg-dumps-old"]["error"], "restore_mismatch")
        members = self.passes()[-1]["parameters"]["members"]
        self.assertTrue(any(
            m["member"] == "class:pg-dumps-old" and m["member_result"] == "failed" and m["reason_code"] == "restore_mismatch"
            for m in members
        ))

    # spec: specs/ap/archive.md#R54
    def test_pg_dumps_sigterm_during_prove_forwards_to_child(self):
        rid = "pg-dumps-old-older-2d-20261224T000000Z-88888888"
        self.seed_log([make_rec(rid, "pg-dumps-old", state="verified")])
        self.set_archive_cfg({"sleep_prove": {rid: 10}})
        env = dict(os.environ, AP_ARCHIVE_STATE=str(self.state), AP_BACKUP_CONFIG=str(self.cfg_path), AP_AUTO_PRUNE_CPU_SAMPLE_SECONDS="0")
        proc = subprocess.Popen(
            [
                sys.executable, "-I", "-B", str(RUNNER),
                "--state", str(self.state), "--config", str(self.cfg_path),
                "--ap-archive", str(self.fake_arch), "--ont", str(self.fake_ont),
                "--free-bytes", "30000000000", "--term-grace", "2",
            ],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        calls_file = self.state / "archive_calls.jsonl"
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            if calls_file.exists() and f'"{rid}"' in calls_file.read_text(encoding="utf-8"):
                break
            time.sleep(0.05)
        if proc.poll() is None:
            proc.send_signal(signal.SIGTERM)
        proc.communicate(timeout=5)
        self.assertTrue((self.state / "got_term").exists())

    # spec: specs/ap/archive.md#R52
    def test_pg_dumps_only_proved_does_not_trigger_backoff(self):
        rid = "pg-dumps-old-older-2d-20261224T000000Z-99999999"
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        (self.state / "cards.jsonl").write_text(json.dumps({"id": "old", "policy": "pol-v3-1", "bytes": 0}) + "\n")
        self.seed_log([make_rec(rid, "pg-dumps-old", state="verified")])
        out = self.run_runner(free_bytes=10_000_000_000, now_iso="2026-12-26T08:00:00Z")
        self.assertEqual(out["classes"]["pg-dumps-old"]["proved"], 1)
        self.assertEqual(out["freed_bytes"], 0)
        self.assertIsNone(out["backoff_until"])

    # spec: specs/ap/archive.md#R54
    def test_pg_dumps_proved_while_backed_off(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        (self.state / "cards.jsonl").write_text(json.dumps({"id": "old", "policy": "pol-v3-1", "bytes": 0}) + "\n")
        self.seed_log([make_rec("e1", "evals-gt7d", state="restorable", size=100_000_000)])
        until = self.run_runner(free_bytes=10_000_000_000, now_iso="2026-12-26T08:00:00Z")["backoff_until"]
        self.assertIsNotNone(until)
        rid = "pg-dumps-old-older-2d-20261224T000000Z-dddddddd"
        self.seed_log([make_rec(rid, "pg-dumps-old", state="verified")])
        (self.state / "archive_calls.jsonl").unlink(missing_ok=True)
        out = self.run_runner(free_bytes=10_000_000_000, now_iso="2026-12-26T10:00:00Z")
        self.assertEqual((out["reason"], out["backoff_until"]), ("backed_off", until))
        self.assertEqual(self.archive_calls(), [["prove", rid]])

    # spec: specs/ap/archive.md#R54
    def test_pg_dumps_missing_local_dump_dir_still_proves(self):
        rid = "pg-dumps-old-older-2d-20261224T000000Z-cccccccc"
        missing_dir = Path(self.tmp.name) / "nonexistent-pg-dumps"
        self.seed_log([make_rec(rid, "pg-dumps-old", state="verified")])
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_PG_DUMPS": str(missing_dir)}):
            out = self.run_runner(free_bytes=30_000_000_000)
        self.assertEqual(out["status"], "ok")
        self.assertEqual(out["classes"]["pg-dumps-old"]["proved"], 1)
        self.assertEqual(self.archive_calls(), [["prove", rid]])

    # spec: specs/ap/archive.md#R52
    def test_free_goal_30gb_boundary(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        self.seed_log([make_rec("f1", "evals-gt7d", state="restorable", size=100_000_000)])
        out_work = self.run_runner(free_bytes=29_900_000_000)
        self.assertEqual(out_work["classes"]["evals-gt7d"]["pruned"], 1)

        (self.state / "archive_calls.jsonl").unlink(missing_ok=True)
        (self.state / "auto-prune-last.json").unlink(missing_ok=True)
        self.seed_log([make_rec("f2", "evals-gt7d", state="restorable", size=100_000_000)])
        out_stop = self.run_runner(free_bytes=30_000_000_000)
        self.assertEqual((out_stop["status"], out_stop["reason"]), ("ok", "enough_room"))
        self.assertEqual(self.archive_calls(), [])

    # spec: specs/ap/archive.md#R52
    def test_moved_limit_cards_sum_boundaries(self):
        # Sum 0 -> works
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        (self.state / "cards.jsonl").write_text(json.dumps({"id": "c0", "policy": "pol-v3-1", "bytes": 0}) + "\n")
        self.seed_log([make_rec("m0", "evals-gt7d", state="restorable", size=200_000_000)])
        out0 = self.run_runner(free_bytes=10_000_000_000)
        self.assertEqual(out0["classes"]["evals-gt7d"]["pruned"], 1)

        # Sum 17.9 GB -> works with small archive only
        (self.state / "archive_calls.jsonl").unlink(missing_ok=True)
        (self.state / "auto-prune-last.json").unlink(missing_ok=True)
        (self.state / "cards.jsonl").write_text(json.dumps({"id": "c1", "policy": "pol-v3-1", "bytes": 17_900_000_000}) + "\n")
        self.seed_log([
            make_rec("m-big", "evals-gt7d", state="restorable", size=200_000_000),
            make_rec("m-small", "evals-gt7d", state="restorable", size=100_000_000),
        ])
        out1 = self.run_runner(free_bytes=10_000_000_000)
        pruned1 = [c[1] for c in self.archive_calls() if c[0] == "prune"]
        self.assertEqual(pruned1, ["m-small"])
        self.assertEqual(out1["classes"]["evals-gt7d"]["pruned"], 1)

        # Sum 18 GB -> moved_limit, no plan/upload/prune
        (self.state / "archive_calls.jsonl").unlink(missing_ok=True)
        (self.state / "auto-prune-last.json").unlink(missing_ok=True)
        (self.state / "cards.jsonl").write_text(json.dumps({"id": "c2", "policy": "pol-v3-1", "bytes": 18_000_000_000}) + "\n")
        self.seed_log([make_rec("m-any", "evals-gt7d", state="restorable", size=1)])
        out2 = self.run_runner(free_bytes=10_000_000_000)
        self.assertEqual((out2["status"], out2["reason"]), ("ok", "moved_limit"))
        self.assertEqual(self.archive_calls(), [])

    # spec: specs/ap/archive.md#R55
    def test_moved_limit_skips_oversized_and_prunes_smaller_same_pass(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        (self.state / "cards.jsonl").write_text(json.dumps({"id": "old", "policy": "pol-v3-1", "bytes": 17_500_000_000}) + "\n")
        self.seed_log([
            make_rec("a-big", "evals-gt7d", state="restorable", size=1_000_000_000),
            make_rec("b-small", "evals-gt7d", state="restorable", size=400_000_000),
        ])
        out = self.run_runner(free_bytes=10_000_000_000)
        self.assertEqual(out["status"], "ok")
        pruned = [c[1] for c in self.archive_calls() if c[0] == "prune"]
        self.assertEqual(pruned, ["b-small"])
        self.assertEqual(out["classes"]["evals-gt7d"]["pruned"], 1)

    # spec: specs/ap/archive.md#R55
    def test_moved_limit_counts_other_policy_and_no_policy_cards(self):
        self.set_ont_cfg({"policies": [make_policy(key="pol-v3-1", mode="enforce")]})
        (self.state / "cards.jsonl").write_text(
            json.dumps({"id": "x1", "policy": "other-policy", "bytes": 10_000_000_000}) + "\n"
            + json.dumps({"id": "x2", "bytes": 8_000_000_000}) + "\n"
        )
        self.seed_log([make_rec("o1", "evals-gt7d", state="restorable", size=100)])
        out = self.run_runner(free_bytes=10_000_000_000)
        self.assertEqual((out["status"], out["reason"]), ("ok", "moved_limit"))
        self.assertEqual(self.archive_calls(), [])

    # spec: specs/ap/archive.md#R52
    def test_moved_limit_damaged_or_invalid_or_link_cards(self):
        cases = (
            ("damaged_json", "{not json\n"),
            ("missing_bytes", json.dumps({"id": "old", "policy": "pol-v3-1"}) + "\n"),
            ("negative_bytes", json.dumps({"id": "old", "policy": "pol-v3-1", "bytes": -1}) + "\n"),
            ("float_bytes", json.dumps({"id": "old", "policy": "pol-v3-1", "bytes": 1.5}) + "\n"),
            ("string_bytes", json.dumps({"id": "old", "policy": "pol-v3-1", "bytes": "100"}) + "\n"),
            ("bool_bytes", json.dumps({"id": "old", "policy": "pol-v3-1", "bytes": True}) + "\n"),
            ("null_bytes", json.dumps({"id": "old", "policy": "pol-v3-1", "bytes": None}) + "\n"),
            ("non_dict", "[]\n"),
            ("symlink", None),
        )
        for name, content in cases:
            with self.subTest(case=name):
                cards_p = self.state / "cards.jsonl"
                cards_p.unlink(missing_ok=True)
                (self.state / "archive_calls.jsonl").unlink(missing_ok=True)
                (self.state / "auto-prune-last.json").unlink(missing_ok=True)
                self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
                self.seed_log([make_rec("d1", "evals-gt7d", state="restorable", size=100)])
                if name == "symlink":
                    target = Path(self.tmp.name) / "real-cards.jsonl"
                    target.write_text(json.dumps({"id": "ok", "bytes": 0}) + "\n", encoding="utf-8")
                    os.symlink(target, cards_p)
                else:
                    cards_p.write_text(content, encoding="utf-8")
                out = self.run_runner(free_bytes=10_000_000_000)
                self.assertEqual((out["status"], out["reason"]), ("ok", "moved_limit"))
                self.assertEqual(self.archive_calls(), [])

    # spec: specs/ap/archive.md#R52
    def test_moved_limit_missing_cards_works(self):
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        (self.state / "cards.jsonl").unlink(missing_ok=True)
        self.seed_log([make_rec("ms1", "evals-gt7d", state="restorable", size=100_000_000)])
        out = self.run_runner(free_bytes=10_000_000_000)
        self.assertEqual(out["status"], "ok")
        self.assertEqual(out["classes"]["evals-gt7d"]["pruned"], 1)

    # spec: specs/ap/archive.md#R52
    def test_moved_limit_proves_dump_no_backoff_ok(self):
        rid = "pg-dumps-old-older-2d-20261224T000000Z-eeeeeeee"
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        (self.state / "cards.jsonl").write_text(json.dumps({"id": "full", "policy": "pol-v3-1", "bytes": 18_000_000_000}) + "\n")
        self.seed_log([
            make_rec("ev1", "evals-gt7d", state="restorable", size=100),
            make_rec(rid, "pg-dumps-old", state="uploaded"),
        ])
        out = self.run_runner(free_bytes=10_000_000_000)
        self.assertEqual((out["status"], out["reason"]), ("ok", "moved_limit"))
        self.assertIsNone(out["backoff_until"])
        self.assertEqual(self.archive_calls(), [["upload", "--verify", rid], ["prove", rid]])
        self.assertEqual(out["classes"]["pg-dumps-old"]["verified"], 1)
        self.assertEqual(out["classes"]["pg-dumps-old"]["proved"], 1)

    # spec: specs/ap/archive.md#R55
    def test_moved_limit_dry_run_skips_oversized_eligible_count(self):
        self.set_ont_cfg({"policies": [make_policy(mode="dry_run")]})
        (self.state / "cards.jsonl").write_text(json.dumps({"id": "old", "policy": "pol-v3-1", "bytes": 17_500_000_000}) + "\n")
        self.seed_log([
            make_rec("dr-big", "evals-gt7d", state="restorable", size=1_000_000_000),
            make_rec("dr-small", "evals-gt7d", state="restorable", size=400_000_000),
        ])
        out = self.run_runner(free_bytes=10_000_000_000)
        self.assertEqual(out["status"], "ok")
        self.assertFalse(any(c[0] == "prune" for c in self.archive_calls()))
        self.assertEqual(out["classes"]["evals-gt7d"]["dry_run_eligible"], 1)
        gate_targets = [
            c["body"]["parameters"]["archive_word_target"]
            for c in self.ont_calls()
            if c["args"][:2] == ["fn", "sql_auto_prune_gate_ok"]
        ]
        self.assertEqual(gate_targets, ["ap-archive:evals-gt7d:dr-small"])

    # spec: specs/ap/archive.md#R55
    def test_cut_prune_freed_bytes_reach_sum_on_next_pass(self):
        # Case 1: cut while still restorable with partial bytes_freed written to log.jsonl
        self.set_ont_cfg({"policies": [make_policy(mode="enforce")]})
        (self.state / "cards.jsonl").write_text(json.dumps({"id": "old", "policy": "pol-v3-1", "bytes": 0}) + "\n")
        self.seed_log([make_rec("cut1", "evals-gt7d", state="restorable", size=2_000_000_000)])
        self.set_archive_cfg({"cut_partial_prune": {"cut1": [1_500_000_000, 500_000_000]}})
        out1 = self.run_runner(free_bytes=10_000_000_000)
        self.assertEqual(out1["reason"], "stopped")
        self.assertEqual(sum(c["bytes"] for c in self.cards() if c.get("id") == "cut1"), 1_500_000_000)
        # Next pass finishes cut1; total bytes in cards.jsonl for cut1 must be 2_000_000_000 (not 500M, not 3.5G)
        out2 = self.run_runner(free_bytes=10_000_000_000)
        self.assertEqual(out2["status"], "ok")
        cut1_sum = sum(c["bytes"] for c in self.cards() if c.get("id") == "cut1")
        self.assertEqual(cut1_sum, 2_000_000_000)

        # Case 2: cut after state=pruned written to log.jsonl before finish_policy_prune succeeded
        (self.state / "archive_calls.jsonl").unlink(missing_ok=True)
        (self.state / "auto-prune-last.json").unlink(missing_ok=True)
        self.seed_log([make_rec("cut2", "evals-gt7d", state="restorable", size=1_000_000_000)])
        self.set_archive_cfg({"fail_after_pruned": {"cut2": 700_000_000}})
        out3 = self.run_runner(free_bytes=10_000_000_000)
        self.assertEqual(out3["reason"], "policy_changed")
        # Next pass reconciles cut2's bytes_freed from log.jsonl even though it is no longer restorable
        self.set_archive_cfg({})
        self.run_runner(free_bytes=10_000_000_000)
        cut2_sum = sum(c["bytes"] for c in self.cards() if c.get("id") == "cut2")
        self.assertEqual(cut2_sum, 700_000_000)

    # spec: specs/ap/archive.md#R55
    def test_append_card_never_falls_back_to_archive_size(self):
        import importlib.machinery, importlib.util
        loader = importlib.machinery.SourceFileLoader("ap_auto_prune_card", str(RUNNER))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)
        fd = mod.open_state_dir(str(self.state))
        try:
            mod.append_card(fd, {"id": "nb", "class": "evals-gt7d", "bytes": 999_999}, "pol-v3-1", NOW_ISO)
            mod.append_card(fd, {"id": "bb", "class": "evals-gt7d", "bytes": 888_888, "bytes_freed": True}, "pol-v3-1", NOW_ISO)
        finally:
            os.close(fd)
        cards = self.cards()
        self.assertEqual(cards[0]["bytes"], 0)
        self.assertEqual(cards[1]["bytes"], 0)


if __name__ == "__main__":
    unittest.main()
