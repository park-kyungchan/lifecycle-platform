#!/usr/bin/env python3
"""Seeded random walks against scripts/ap-auto-prune (Walk 1) and do_prune_policy for agy-sessions (Walk 2) and session-records (Walk 3).

Specs: specs/ap/archive.md R5, R26, R60, R63-R65.
Default seed counts fit well within 60 seconds together.
Override with AP_WALK_SCALE (e.g. 50), AP_WALK_SEEDS_RUNNER, AP_WALK_SEEDS_DELETE, or AP_WALK_SEEDS_SESSION.
"""
import contextlib
import datetime
import errno
import gzip
import hashlib
import importlib.machinery
import importlib.util
import io
import json
import os
import random
import shutil
import signal
import socket
import sqlite3
import stat
import subprocess
import sys
import tempfile
import traceback
import unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
RUNNER_PATH = REPO / "scripts" / "ap-auto-prune"
ARCHIVE_PATH = REPO / "scripts" / "ap-archive"

BASE_NOW_ISO = "2026-12-26T08:00:00Z"  # Saturday 08:00 UTC (not lesson hours)
LESSON_NOW_ISO = "2026-12-28T04:00:00Z"  # Monday 04:00 UTC (lesson hours)
FUTURE_ISO = "2027-01-20T08:00:00Z"
PAST_ISO = "2026-12-19T08:00:00Z"
OLD_TS = int(datetime.datetime(2026, 12, 10, 8, 0, 0, tzinfo=datetime.timezone.utc).timestamp())
DAY = 86400

SCALE = max(1, int(os.environ.get("AP_WALK_SCALE", "1")))
DEFAULT_RUNNER_SEEDS = int(os.environ.get("AP_WALK_SEEDS_RUNNER", str(120 * SCALE)))
DEFAULT_DELETE_SEEDS = int(os.environ.get("AP_WALK_SEEDS_DELETE", str(60 * SCALE)))
DEFAULT_SESSION_SEEDS = int(os.environ.get("AP_WALK_SEEDS_SESSION", str(60 * SCALE)))

if min(DEFAULT_RUNNER_SEEDS, DEFAULT_DELETE_SEEDS, DEFAULT_SESSION_SEEDS) < 1:
    raise SystemExit("AP_WALK_SEEDS_RUNNER, AP_WALK_SEEDS_DELETE, and AP_WALK_SEEDS_SESSION must be at least 1: a walk without a seed shows nothing")

UUIDS = (
    "11111111-1111-4111-8111-111111111111",
    "22222222-2222-4222-8222-222222222222",
    "33333333-3333-4333-8333-333333333333",
    "44444444-4444-4444-8444-444444444444",
)
PROTECTED_WORDS = ("edu", "phone", "acad", "academy", "education", "studio", "music")

REAL_ARCHIVE_CODES = (
    "readback_mismatch",
    "restore_mismatch",
    "delete_failed",
    "remote_failed",
    "stream_failed",
    "store_record_failed",
    "policy_apply_refused",
    "stopped",
    "busy",
    "remote_missing",
    "recipient_missing",
    "store_unreadable",
    "store_unqualified",
    "proc_unreadable",
    "held_paths_unreadable",
    "state_write_failed",
    "archive_state_invalid",
    "policy_expired",
    "policy_missing",
    "policy_unreadable",
    "policy_mismatch",
    "policy_class_not_allowed",
    "policy_expiry_missing",
    "policy_expiry_invalid",
    "archive_bytes_missing",
    "source_changed",
    "timeout",
)
GATE_REFUSAL_CODES = (
    "grace_not_elapsed",
    "bytes_day_exceeded",
    "bytes_cycle_exceeded",
    "files_cycle_exceeded",
    "active_hold_blocks_prune",
)
# Codes that can legitimately fail a single archive in Walk 1 chaos (not class-stop unless in CLASS_STOP_CODES)
PER_ARCHIVE_FAIL_CODES = (
    "readback_mismatch",
    "restore_mismatch",
    "delete_failed",
    "remote_failed",
    "stream_failed",
    "store_record_failed",
    "timeout",
)
ALL_LOG_STATES = ("uploading", "abandoned", "uploaded", "verified", "restorable", "pruned", "closed")
WALK1_CLASSES = ("agy-sessions", "session-records")
POLICY_KINDS = (
    "none",
    "two",
    "dry_run",
    "enforce",
    "enforce_agy",
    "enforce_session",
    "dry_run_agy",
    "dry_run_session",
    "expired",
    "revoked",
    "other_class",
)
STORE_MODES = ("agree", "lag_one", "unreadable")

WALK1_EVENT_KINDS = (
    "promote",
    "revoke",
    "expire",
    "other_policy",
    "policy_class_swap",
    "stop",
    "sigterm",
    "lesson_hour",
    "busy",
    "drive_away",
    "timeout_call",
    "partial_prune",
    "new_conv",
)

WALK2_EVENT_KINDS = (
    "change_content",
    "grow",
    "replace_same_size_time",
    "become_symlink",
    "hard_link",
    "open_file",
    "new_file",
    "active_id",
    "wal_bytes",
    "stop",
    "policy_ends",
    "store_fail",
    "kill",
)

WALK3_EVENT_KINDS = (
    "stop",
    "policy_ended",
    "policy_replaced",
    "second_policy",
    "jsonl_grow",
    "jsonl_replace_same_size_time",
    "jsonl_become_symlink",
    "jsonl_hard_link",
    "new_file",
    "new_nested_jsonl",
    "open_file",
    "session_resumed",
    "unnamed_claude",
    "half_sessions_file",
    "pid_reused",
    "add_held_path",
    "append_protected_cwd",
    "mark_fail",
    "store_fail",
    "kill",
)


def _load_module(name, path):
    loader = importlib.machinery.SourceFileLoader(name, str(path))
    spec = importlib.util.spec_from_loader(name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _varint(n):
    out = bytearray()
    while n >= 0x80:
        out.append((n & 0x7F) | 0x80)
        n >>= 7
    out.append(n)
    return bytes(out)


def _policy_obj(key="pol-v3-1", mode="dry_run", status="active", profile="v3_host_restore",
                expires_at=FUTURE_ISO, classes=("agy-sessions",)):
    v = lambda val: {"kind": "value", "value": val}
    fields = {
        "policy_key": v(key),
        "status": v(status),
        "mode": v(mode),
        "verification_profile": v(profile),
        "classes": v(list(classes)),
    }
    if expires_at is not None:
        fields["expires_at"] = v(expires_at)
    return {
        "id": {
            "object_type": "standing_prune_policy",
            "namespace": {"instance": "vps://palantirkc", "account": "root"},
            "native_key": key,
        },
        "head": {"fields": fields},
    }


def _policy_list(kind):
    if kind == "none":
        return []
    if kind == "two":
        return [
            _policy_obj("pol-v3-1", mode="enforce", classes=WALK1_CLASSES),
            _policy_obj("pol-v3-2", mode="enforce", classes=WALK1_CLASSES),
        ]
    if kind == "dry_run":
        return [_policy_obj("pol-v3-1", mode="dry_run", classes=WALK1_CLASSES)]
    if kind == "enforce":
        return [_policy_obj("pol-v3-1", mode="enforce", classes=WALK1_CLASSES)]
    if kind == "enforce_agy":
        return [_policy_obj("pol-v3-1", mode="enforce", classes=("agy-sessions",))]
    if kind == "enforce_session":
        return [_policy_obj("pol-v3-1", mode="enforce", classes=("session-records",))]
    if kind == "dry_run_agy":
        return [_policy_obj("pol-v3-1", mode="dry_run", classes=("agy-sessions",))]
    if kind == "dry_run_session":
        return [_policy_obj("pol-v3-1", mode="dry_run", classes=("session-records",))]
    if kind == "expired":
        return [_policy_obj("pol-v3-1", mode="enforce", expires_at=PAST_ISO, classes=WALK1_CLASSES)]
    if kind == "revoked":
        return [_policy_obj("pol-v3-1", mode="enforce", status="revoked", classes=WALK1_CLASSES)]
    if kind == "other_class":
        return [_policy_obj("pol-v3-1", mode="enforce", classes=("evals-gt7d",))]
    return []


def _valid_enforce_for(policies, cls, now_iso):
    matches = []
    now_dt = datetime.datetime.strptime(now_iso, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=datetime.timezone.utc)
    for p in policies:
        f = p["head"]["fields"]
        if f["status"]["value"] != "active" or f["verification_profile"]["value"] != "v3_host_restore":
            continue
        exp = f.get("expires_at", {}).get("value")
        if not exp:
            continue
        exp_dt = datetime.datetime.strptime(exp, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=datetime.timezone.utc)
        if exp_dt > now_dt:
            matches.append(p)
    if len(matches) != 1:
        return False
    f = matches[0]["head"]["fields"]
    return f["mode"]["value"] == "enforce" and cls in f["classes"]["value"]


def _in_lesson_hours(now_iso):
    dt = datetime.datetime.strptime(now_iso, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=datetime.timezone.utc)
    return dt.weekday() == 0 and 4 <= dt.hour < 13


def _shrink_events(events, check_fn):
    """Shrink event list to a 1-minimal failing subsequence (delta-debugging + greedy)."""
    cur = list(events)
    if not cur:
        return cur
    # Try empty first
    if check_fn([]) is not None:
        return []
    # Delta-debugging chunks
    n = 2
    while len(cur) >= 2:
        chunk = max(1, len(cur) // n)
        removed = False
        i = 0
        while i < len(cur):
            cand = cur[:i] + cur[i + chunk:]
            if check_fn(cand) is not None:
                cur = cand
                removed = True
                n = max(2, n - 1)
                break
            i += chunk
        if not removed:
            if n >= len(cur):
                break
            n = min(len(cur), n * 2)
    # Final 1-minimal pass
    changed = True
    while changed and len(cur) > 0:
        changed = False
        for i in range(len(cur)):
            cand = cur[:i] + cur[i + 1:]
            if check_fn(cand) is not None:
                cur = cand
                changed = True
                break
    return cur


# ==============================================================================
# Walk 1: scripts/ap-auto-prune main()
# ==============================================================================

def _gen_runner_scenario(rng):
    n_arch = rng.randint(0, 8)
    archives = []
    for i in range(n_arch):
        cls = rng.choice(WALK1_CLASSES)
        days = 1 if cls == "agy-sessions" else 3
        rid = f"{cls}-older-{days}d-20261224T00000{i}Z-0000000{i}"
        st = rng.choice(ALL_LOG_STATES)
        size = rng.randint(10, 500)
        has_pk = (st == "pruned" and rng.random() < 0.7) or (st == "closed" and rng.random() < 0.8)
        fail_code = None
        fail_rc = 3
        if rng.random() < 0.35:
            fail_code = rng.choice(REAL_ARCHIVE_CODES)
            if fail_code in ("busy", "remote_missing", "recipient_missing", "store_unreadable",
                             "store_unqualified", "proc_unreadable", "held_paths_unreadable",
                             "policy_expired", "policy_missing", "policy_unreadable",
                             "policy_mismatch", "policy_class_not_allowed",
                             "policy_expiry_missing", "policy_expiry_invalid",
                             "archive_bytes_missing", "archive_state_invalid"):
                fail_rc = 2
            elif fail_code in GATE_REFUSAL_CODES:
                fail_rc = 2
            else:
                fail_rc = rng.choice((2, 3))
        archives.append({
            "id": rid,
            "class": cls,
            "state": st,
            "bytes": size,
            "bytes_freed": size if st == "closed" else (rng.randint(0, size // 2) if st == "restorable" and rng.random() < 0.2 else 0),
            "has_pk": has_pk,
            "pk": "pol-v3-1" if has_pk and rng.random() < 0.5 else ("pol-old" if has_pk else None),
            "fail_code": fail_code,
            "fail_rc": fail_rc,
            "always_fail": bool(fail_code) and rng.random() < 0.6,
        })
    policy_kind = rng.choice(POLICY_KINDS)
    store_mode = rng.choice(STORE_MODES)
    n_passes = rng.randint(1, 8)
    n_events = rng.randint(0, 14)
    events = []
    for _ in range(n_events):
        events.append({
            "pass_idx": rng.randint(0, n_passes - 1),
            "at_call": rng.randint(0, 22),
            "kind": rng.choice(WALK1_EVENT_KINDS),
            "k": rng.randint(1, 4),
            "cls": rng.choice(WALK1_CLASSES),
            "classes": list(rng.choice((("agy-sessions",), ("session-records",), WALK1_CLASSES, ("evals-gt7d",)))),
        })
    return {
        "archives": archives,
        "policy_kind": policy_kind,
        "store_mode": store_mode,
        "n_passes": n_passes,
        "events": events,
    }


def _run_walk1(runner_mod, scenario, events, check_starvation=True):
    """Execute Walk 1 scenario with given events. Returns (rule, detail) or None."""
    with tempfile.TemporaryDirectory() as td:
        state_dir = Path(td) / "state"
        state_dir.mkdir(mode=0o700)
        cfg_path = Path(td) / "backup.json"
        cfg_path.write_text(json.dumps({"remote": "gdrive-lifecycle:test"}), encoding="utf-8")
        log_path = state_dir / "log.jsonl"

        classes = tuple(runner_mod.CLASSES)
        # Build initial log + store state
        init_log = {}
        store_states = {}
        archive_fail = {}
        for a in scenario["archives"]:
            cls = a.get("class", "agy-sessions")
            rec = {
                "id": a["id"],
                "class": cls,
                "state": a["state"],
                "bytes": a["bytes"],
                "sessions": 1,
                "files": 1,
                "cutoff": "2026-12-24T00:00:00Z",
                "bytes_freed": a["bytes_freed"],
                "remote_id": f"r-{a['id']}" if a["state"] in ("verified", "restorable", "pruned", "closed") else "",
            }
            if a["pk"]:
                rec["prune_policy_id"] = a["pk"]
            init_log[a["id"]] = rec
            if scenario["store_mode"] == "lag_one" and a["state"] == "restorable":
                store_states[a["id"]] = "verified"
            else:
                store_states[a["id"]] = a["state"]
            if a["fail_code"]:
                archive_fail[a["id"]] = (a["fail_rc"], a["fail_code"], a["always_fail"])

        def write_log_line(rec):
            with open(log_path, "a", encoding="utf-8") as f:
                f.write(json.dumps(rec) + "\n")

        def read_log():
            out = {}
            if log_path.exists():
                for line in log_path.read_text(encoding="utf-8").splitlines():
                    if line.strip():
                        o = json.loads(line)
                        out[o["id"]] = o
            return out

        for rec in init_log.values():
            write_log_line(rec)

        policies = _policy_list(scenario["policy_kind"])
        store_unreadable = scenario["store_mode"] == "unreadable"
        now_iso = BASE_NOW_ISO
        upload_queues = {c: [] for c in classes}
        upload_seq = 0
        busy_next = False
        drive_away_left = 0
        timeout_next = False
        partial_prune_next = False
        ev_by_pass = {}
        for ev in events:
            ev_by_pass.setdefault(ev["pass_idx"], []).append(ev)

        def snapshot_env():
            return {
                "valid_enforce": {c: _valid_enforce_for(policies, c, now_iso) for c in classes},
                "stop": (state_dir / "STOP").exists(),
                "lesson": _in_lesson_hours(now_iso),
                "term": runner_mod._TERM_REQUESTED,
            }

        def apply_event(ev):
            nonlocal policies, now_iso, busy_next, drive_away_left, timeout_next, partial_prune_next, upload_seq
            k = ev["kind"]
            ev_classes = tuple(ev.get("classes") or classes)
            if k == "promote":
                if not policies:
                    policies = [_policy_obj("pol-v3-1", mode="enforce", classes=ev_classes)]
                else:
                    for p in policies:
                        p["head"]["fields"]["mode"]["value"] = "enforce"
            elif k == "revoke":
                for p in policies:
                    p["head"]["fields"]["status"]["value"] = "revoked"
            elif k == "expire":
                for p in policies:
                    p["head"]["fields"]["expires_at"]["value"] = PAST_ISO
            elif k == "other_policy":
                policies.append(_policy_obj(f"pol-extra-{len(policies)+1}", mode="enforce", classes=ev_classes))
            elif k == "policy_class_swap":
                for p in policies:
                    p["head"]["fields"]["classes"]["value"] = list(ev_classes)
            elif k == "stop":
                (state_dir / "STOP").write_text("", encoding="utf-8")
            elif k == "sigterm":
                runner_mod._on_term(signal.SIGTERM, None)
            elif k == "lesson_hour":
                now_iso = LESSON_NOW_ISO
                os.environ["AP_ARCHIVE_NOW"] = now_iso
            elif k == "busy":
                busy_next = True
            elif k == "drive_away":
                drive_away_left = ev.get("k", 2)
            elif k == "timeout_call":
                timeout_next = True
            elif k == "partial_prune":
                partial_prune_next = True
            elif k == "new_conv":
                idx = upload_seq
                upload_seq += 1
                cls = ev.get("cls", "agy-sessions")
                if cls not in upload_queues:
                    cls = "agy-sessions"
                days = 1 if cls == "agy-sessions" else 3
                nid = f"{cls}-older-{days}d-20261225T0000{idx:02d}Z-new{idx:05d}"
                upload_queues[cls].append({
                    "id": nid,
                    "class": cls,
                    "state": "uploaded",
                    "bytes": 100,
                    "sessions": 1,
                    "files": 1,
                    "cutoff": "2026-12-25T00:00:00Z",
                    "bytes_freed": 0,
                })

        def run_one_pass(pass_idx, pass_events, calm=False):
            nonlocal busy_next, drive_away_left, timeout_next, partial_prune_next, store_unreadable, now_iso, policies
            runner_mod._TERM_REQUESTED = False
            runner_mod._ACTIVE_PGID = None
            os.environ["AP_ARCHIVE_NOW"] = now_iso

            start_log = read_log()
            start_freed = {k: (v.get("bytes_freed") if type(v.get("bytes_freed")) is int else 0) for k, v in start_log.items()}
            already_enforced_keys = {
                c: {v.get("prune_policy_id") for v in start_log.values() if v.get("class") == c and v.get("prune_policy_id")}
                for c in classes
            }

            call_idx = 0
            prev_snap = snapshot_env()
            ever_valid_enforce = {c: prev_snap["valid_enforce"][c] for c in classes}
            begun_prunes = {c: [] for c in classes}
            pruned_this_pass = []
            failed_this_pass = set()
            recorded_passes = []
            events_pending = list(pass_events)
            violation = None

            def tick_events():
                nonlocal call_idx, prev_snap
                prev_snap = snapshot_env()
                for ev in list(events_pending):
                    if ev["at_call"] == call_idx:
                        apply_event(ev)
                        events_pending.remove(ev)
                cur = snapshot_env()
                for c in classes:
                    if cur["valid_enforce"][c]:
                        ever_valid_enforce[c] = True
                call_idx += 1

            def fail_viol(rule, detail):
                nonlocal violation
                if violation is None:
                    violation = (rule, detail)

            def cls_of(rid):
                rec = read_log().get(rid)
                if rec and rec.get("class") in classes:
                    return rec["class"]
                for c in classes:
                    if rid.startswith(c + "-"):
                        return c
                return "agy-sessions"

            def note_begun(rid, pol_key):
                c = cls_of(rid)
                if pol_key not in already_enforced_keys[c]:
                    begun_prunes[c].append(rid)
                    if len(begun_prunes[c]) > 1:
                        fail_viol("W1.2", f"first enforced pass begun >1 prune in {c}: {begun_prunes[c]}")

            def fake_run_archive(cmd, env, timeout, grace):
                nonlocal busy_next, drive_away_left, timeout_next, partial_prune_next
                # cmd = [py, "-I", "-B", ap_archive, *args]
                args = cmd[4:]
                snap_before_events = snapshot_env()
                tick_events()
                snap_at_call = snapshot_env()
                verb = args[0] if args else ""
                pol_key = args[args.index("--policy") + 1] if "--policy" in args else ""

                if verb == "prune":
                    rid = args[1]
                    c = cls_of(rid)
                    # Rule 1: No prune call unless valid enforce policy naming this class, no STOP, no lesson hour
                    ok_now = snap_at_call["valid_enforce"][c] and not snap_at_call["stop"] and not snap_at_call["lesson"] and not snap_at_call["term"]
                    ok_prev = snap_before_events["valid_enforce"][c] and not snap_before_events["stop"] and not snap_before_events["lesson"] and not snap_before_events["term"]
                    if not (ok_now or ok_prev):
                        fail_viol("W1.1", f"prune({rid}, cls={c}) called without valid enforce/stop/lesson: before={snap_before_events} at={snap_at_call}")
                    # Rule 3: No archive pruned unless log calls it restorable (or pruned w/ policy id), and not already failed
                    cur_rec = read_log().get(rid)
                    if cur_rec is None or not (cur_rec.get("state") == "restorable" or (cur_rec.get("state") == "pruned" and cur_rec.get("prune_policy_id"))):
                        fail_viol("W1.3", f"prune({rid}) on invalid log state={None if cur_rec is None else cur_rec.get('state')}")
                    if rid in failed_this_pass:
                        fail_viol("W1.3", f"prune({rid}) after it already failed in this pass")

                if timeout_next:
                    timeout_next = False
                    if verb == "prune" and args[1] in read_log():
                        failed_this_pass.add(args[1])
                        note_begun(args[1], pol_key)
                    return 3, None, "timeout"

                if busy_next:
                    busy_next = False
                    return 2, None, "busy"

                if drive_away_left > 0 and verb != "plan":
                    drive_away_left -= 1
                    if verb in ("upload", "prove", "prune") and len(args) >= 2:
                        rid = args[2] if args[:2] == ["upload", "--verify"] else (args[1] if verb != "upload" else None)
                        if rid:
                            failed_this_pass.add(rid)
                    if verb == "prune":
                        note_begun(args[1], pol_key)
                    return 3, None, "remote_failed"

                if verb == "plan":
                    cls = args[1]
                    q = upload_queues.get(cls, [])
                    return 0, {"class": cls, "files": len(q), "bytes": q[0]["bytes"] if q else 0}, None

                if verb == "upload" and len(args) == 2:
                    cls = args[1]
                    q = upload_queues.get(cls, [])
                    if not q:
                        return 0, {"state": "nothing_selected"}, None
                    rec = q.pop(0)
                    write_log_line(rec)
                    store_states[rec["id"]] = rec["state"]
                    return 0, rec, None

                if args[:2] == ["upload", "--verify"] and len(args) == 3:
                    rid = args[2]
                    if rid in archive_fail and (not calm or (archive_fail[rid][2] and archive_fail[rid][1] in PER_ARCHIVE_FAIL_CODES)):
                        rc, code, always = archive_fail[rid]
                        if not always:
                            del archive_fail[rid]
                        failed_this_pass.add(rid)
                        return rc, None, code
                    rec = dict(read_log()[rid], state="verified", remote_id=f"r-{rid}")
                    write_log_line(rec)
                    store_states[rid] = "verified"
                    return 0, rec, None

                if verb == "prove" and len(args) == 2:
                    rid = args[1]
                    if rid in archive_fail and (not calm or (archive_fail[rid][2] and archive_fail[rid][1] in PER_ARCHIVE_FAIL_CODES)):
                        rc, code, always = archive_fail[rid]
                        if not always:
                            del archive_fail[rid]
                        failed_this_pass.add(rid)
                        return rc, None, code
                    rec = dict(read_log()[rid], state="restorable")
                    write_log_line(rec)
                    store_states[rid] = "restorable"
                    return 0, rec, None

                if verb == "prune" and len(args) >= 2:
                    rid = args[1]
                    if partial_prune_next:
                        partial_prune_next = False
                        cur = read_log()[rid]
                        prev_b = cur.get("bytes_freed") if type(cur.get("bytes_freed")) is int else 0
                        part = max(1, cur.get("bytes", 1) // 2)
                        rec = dict(cur, state="restorable", bytes_freed=min(cur.get("bytes", part), prev_b + part), prune_policy_id=pol_key)
                        write_log_line(rec)
                        note_begun(rid, pol_key)
                        failed_this_pass.add(rid)
                        return 3, rec, "delete_failed"
                    if rid in archive_fail and (not calm or (archive_fail[rid][2] and archive_fail[rid][1] in PER_ARCHIVE_FAIL_CODES)):
                        rc, code, always = archive_fail[rid]
                        if not always:
                            del archive_fail[rid]
                        if rc != 2:
                            note_begun(rid, pol_key)
                        failed_this_pass.add(rid)
                        return rc, None, code
                    note_begun(rid, pol_key)
                    cur = read_log()[rid]
                    rec = dict(cur, state="closed", bytes_freed=cur.get("bytes", 0), prune_policy_id=pol_key)
                    write_log_line(rec)
                    store_states[rid] = "closed"
                    pruned_this_pass.append(rid)
                    return 0, rec, None

                return 2, None, "usage"

            def fake_ont_call(ont_bin, args, body, env, timeout=120.0):
                tick_events()
                if store_unreadable and args != ["action", "apply", "--client", "ap-auto-prune"]:
                    return "unreadable", None
                if args == ["search"]:
                    if store_unreadable:
                        return "unreadable", None
                    objs = policies if body.get("object_type") == "standing_prune_policy" else []
                    return "ok", {"status": "ok", "result": {"objects": objs, "continuation": None}}
                if args == ["fn", "sql_auto_prune_gate_ok"]:
                    if store_unreadable:
                        return "unreadable", None
                    wt = body["parameters"]["archive_word_target"]
                    rid = wt.rsplit(":", 1)[-1]
                    pk = body["parameters"]["policy_key"]
                    pol = next((p for p in policies if p["id"]["native_key"] == pk), None)
                    if pol is None:
                        return "ok", {"answer": "policy_or_archive_missing"}
                    pf = pol["head"]["fields"]
                    if pf["status"]["value"] != "active":
                        return "ok", {"answer": "policy_not_active"}
                    if pf["mode"]["value"] != "enforce":
                        return "ok", {"answer": "policy_not_enforced"}
                    exp = pf.get("expires_at", {}).get("value")
                    if not exp or exp <= now_iso:
                        return "ok", {"answer": "policy_expired"}
                    cls = wt.split(":")[1] if wt.count(":") >= 2 else ""
                    if cls not in pf["classes"]["value"]:
                        return "ok", {"answer": "class_not_in_policy"}
                    if store_states.get(rid) != "restorable":
                        return "ok", {"answer": "archive_state_invalid"}
                    return "ok", {"answer": "ok"}
                if args[:2] == ["action", "apply"]:
                    recorded_passes.append(body)
                    if store_unreadable:
                        return "unreadable", None
                    return "ok", {"status": "ok", "result": {"outcome": "applied", "request_id": body.get("request_id")}}
                return "refused", "unknown_cmd"

            buf = io.StringIO()
            rc = None
            tb = None
            with mock.patch.object(runner_mod, "run_archive", side_effect=fake_run_archive), \
                 mock.patch.object(runner_mod, "ont_call", side_effect=fake_ont_call), \
                 mock.patch.object(runner_mod, "CPU_SAMPLE_SECONDS", 0.0), \
                 mock.patch.object(runner_mod, "mem_available_bytes", return_value=2_000_000_000), \
                 mock.patch.object(runner_mod, "read_proc_stat", return_value=None), \
                 contextlib.redirect_stdout(buf), \
                 contextlib.redirect_stderr(io.StringIO()):
                try:
                    rc = runner_mod.main([
                        "--state", str(state_dir),
                        "--config", str(cfg_path),
                        "--ap-archive", str(ARCHIVE_PATH),
                        "--ont", "ont",
                        "--free-bytes", "10000000000",
                        "--load-wait", "0.05",
                        "--load-poll", "0.01",
                    ])
                except BaseException:
                    tb = traceback.format_exc()

            # Rule 6: exit 0 or 1, never traceback, no lock left, no half-written status file
            if tb is not None:
                return ("W1.6", f"traceback: {tb}")
            if rc not in (0, 1):
                return ("W1.6", f"bad exit code: {rc}")
            lock_path = state_dir / runner_mod.LOCK_NAME
            if lock_path.exists():
                import fcntl
                lfd = os.open(str(lock_path), os.O_RDWR)
                try:
                    fcntl.flock(lfd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    fcntl.flock(lfd, fcntl.LOCK_UN)
                except OSError:
                    return ("W1.6", "lock still held after exit")
                finally:
                    os.close(lfd)
            tmps = list(state_dir.glob(f".{runner_mod.LAST_NAME}.tmp.*"))
            if tmps:
                return ("W1.6", f"temp status files left: {tmps}")
            last_path = state_dir / runner_mod.LAST_NAME
            if not last_path.exists():
                return ("W1.6", "auto-prune-last.json missing")
            try:
                summary = json.loads(last_path.read_text(encoding="utf-8"))
            except ValueError as e:
                return ("W1.6", f"invalid auto-prune-last.json: {e}")

            if violation is not None:
                return violation

            # Rule 5: recorded pass tells the truth, and unnamed classes lose nothing
            end_log = read_log()
            expected_freed = 0
            for rid, rec in end_log.items():
                after_b = rec.get("bytes_freed") if type(rec.get("bytes_freed")) is int else 0
                before_b = start_freed.get(rid, 0)
                if after_b > before_b:
                    expected_freed += after_b - before_b
                c = rec.get("class", "agy-sessions")
                if c in classes and not ever_valid_enforce[c]:
                    if after_b > before_b:
                        return ("W1.1", f"unnamed class {c} freed bytes on {rid}: {before_b} -> {after_b}")
                    if rec.get("state") in ("pruned", "closed") and start_log.get(rid, {}).get("state") not in ("pruned", "closed"):
                        return ("W1.1", f"unnamed class {c} transitioned {rid} to {rec.get('state')}")
            if summary.get("freed_bytes") != expected_freed:
                return ("W1.5", f"freed_bytes mismatch: summary={summary.get('freed_bytes')} expected={expected_freed}")

            if recorded_passes:
                params = recorded_passes[-1]["parameters"]
                outcome = params["outcome"]
                members = params["members"]
                any_arch_failed = any(m["member"].startswith("archive:") and m["member_result"] == "failed" for m in members)
                any_failed = any(m["member_result"] == "failed" for m in members)
                any_ok = any(m["member_result"] == "ok" for m in members)
                if any_arch_failed and any_ok and outcome != "degraded":
                    return ("W1.5", f"archive failed with ok member but outcome={outcome!r} members={members}")
                if any_failed and not any_ok and outcome != "failed":
                    return ("W1.5", f"all members failed but outcome={outcome!r} members={members}")
                if not any_failed and outcome != "ok":
                    return ("W1.5", f"nothing failed but outcome={outcome!r} members={members}")
                pruned_member = any(m.get("reason_code") == "pruned" for m in members)
                if pruned_member and not pruned_this_pass:
                    return ("W1.5", f"reason_code=pruned but nothing pruned: {members}")

            return None

        with mock.patch.object(os, "fsync", lambda _fd: None):
            for p_idx in range(scenario["n_passes"]):
                res = run_one_pass(p_idx, ev_by_pass.get(p_idx, []))
                if res is not None:
                    return res

            # Rule 4: No starvation once everything settles and tools answer
            if check_starvation:
                (state_dir / "STOP").unlink(missing_ok=True)
                now_iso = BASE_NOW_ISO
                store_unreadable = False
                policies = [_policy_obj("pol-v3-1", mode="enforce", classes=classes)]
                busy_next = False
                drive_away_left = 0
                timeout_next = False
                partial_prune_next = False
                # Ensure permanently failing per-archive ids do not block healthy ones, other class, or new uploads
                perm_bad = {rid for rid, (_rc, code, always) in archive_fail.items() if always and code in PER_ARCHIVE_FAIL_CODES}
                for c_idx in range(16):
                    res = run_one_pass(100 + c_idx, [], calm=True)
                    if res is not None:
                        return res
                final_log = read_log()
                for rid, rec in final_log.items():
                    if rid in perm_bad:
                        continue
                    st = rec.get("state")
                    if st in ("uploaded", "verified", "restorable"):
                        return ("W1.4", f"starvation: {rid} still in state={st}")
                    if st == "pruned" and rec.get("prune_policy_id"):
                        return ("W1.4", f"starvation: {rid} still in state=pruned with policy id")
                for c in classes:
                    if upload_queues[c]:
                        return ("W1.4", f"starvation: {len(upload_queues[c])} new {c} still un-uploaded")
        return None


# ==============================================================================
# Walk 2: scripts/ap-archive do_prune_policy()
# ==============================================================================

def _gen_delete_scenario(rng):
    n_units = rng.randint(1, 4)
    units = []
    for i in range(n_units):
        sid = UUIDS[i]
        n_files = rng.randint(0, 8)
        special = rng.choice((
            "none", "none", "none", "none", "none",
            "protected_name", "held", "symlink", "socket", "repo",
        ))
        units.append({
            "sid": sid,
            "n_files": n_files,
            "special": special,
            "word": rng.choice(PROTECTED_WORDS) if special == "protected_name" else None,
        })
    n_events = rng.randint(0, 10)
    events = []
    for _ in range(n_events):
        events.append({
            "at_hook": rng.randint(0, 90),
            "kind": rng.choice(WALK2_EVENT_KINDS),
            "unit_idx": rng.randint(0, n_units - 1),
            "file_idx": rng.randint(0, 8),
        })
    return {"units": units, "events": events}


def _run_walk2(ap, scenario, events, stats=None):
    """Execute Walk 2 scenario with real files and intercepted hooks. Returns (rule, detail) or None."""
    with tempfile.TemporaryDirectory() as td:
        root = os.path.realpath(td)
        state_dir = os.path.join(root, "state")
        proc_dir = os.path.join(root, "proc")
        agy_root = os.path.join(root, "agy")
        neutral = os.path.join(root, "work", "neutral-proj")
        os.makedirs(state_dir, mode=0o700, exist_ok=True)
        os.makedirs(proc_dir, exist_ok=True)
        os.makedirs(neutral, exist_ok=True)

        recip = os.path.join(root, "recip.asc")
        with open(recip, "wb") as f:
            f.write(b"FAKE-KEY")
        cfg = os.path.join(root, "backup.json")
        with open(cfg, "wb") as f:
            f.write(json.dumps({"recipient": recip, "remote": "testremote:enc"}).encode())
        held_list = []

        # Create units and record original manifest + byte copies
        rows = []
        unit_info = []
        orig_copy = {}  # abs_path -> dict(ino, size, mtime_ns, ctime_ns, bytes, sid, is_db)
        special_units = {}  # sid -> reason

        for u in scenario["units"]:
            sid = u["sid"]
            acct_name = f"acct-{u['word']}" if u["special"] == "protected_name" else "acct1"
            cli = os.path.join(agy_root, acct_name, ".gemini", "antigravity-cli")
            db = os.path.join(cli, "conversations", f"{sid}.db")
            brain = os.path.join(cli, "brain", sid)
            os.makedirs(os.path.dirname(db), exist_ok=True)
            os.makedirs(brain, exist_ok=True)

            uri = f"file://{neutral}"
            conn = sqlite3.connect(db)
            conn.execute("CREATE TABLE trajectory_metadata_blob (data BLOB)")
            b = uri.encode("utf-8")
            conn.execute("INSERT INTO trajectory_metadata_blob (data) VALUES (?)", (_varint(len(b)) + b,))
            conn.commit()
            conn.close()
            os.chmod(db, 0o600)
            os.utime(db, (OLD_TS, OLD_TS))

            files = []
            for fi in range(u["n_files"]):
                sub = os.path.join(brain, f"sub{fi % 2}") if fi % 3 == 0 else brain
                os.makedirs(sub, exist_ok=True)
                fp = os.path.join(sub, f"f{fi}.txt")
                body = f"unit-{sid}-file-{fi}-payload-{'x' * (fi + 1)}".encode()
                with open(fp, "wb") as f:
                    f.write(body)
                os.chmod(fp, 0o600)
                os.utime(fp, (OLD_TS, OLD_TS))
                files.append(fp)

            if u["special"] == "held":
                held_list.append(brain)
                special_units[sid] = "held"
            elif u["special"] == "protected_name":
                special_units[sid] = "protected_name"
            elif u["special"] == "symlink":
                link_p = os.path.join(brain, "evil-link")
                os.symlink(neutral, link_p)
                special_units[sid] = "symlink"
            elif u["special"] == "socket":
                sock_p = os.path.join(brain, "s.sock")
                s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                try:
                    old_cwd = os.getcwd()
                    try:
                        os.chdir(brain)
                        s.bind("s.sock")
                    finally:
                        os.chdir(old_cwd)
                finally:
                    s.close()
                special_units[sid] = "socket"
            elif u["special"] == "repo":
                git_dir = os.path.join(brain, ".git")
                os.makedirs(git_dir, exist_ok=True)
                with open(os.path.join(git_dir, "HEAD"), "w") as f:
                    f.write("ref: refs/heads/main\n")
                special_units[sid] = "repo"

            unit_info.append({"sid": sid, "cli": cli, "db": db, "brain": brain, "files": files})
            for p in files + [db]:
                st = os.lstat(p)
                data = Path(p).read_bytes()
                row = {
                    "path": p[1:] if p.startswith("/") else p,
                    "size": st.st_size,
                    "mtime_ns": st.st_mtime_ns,
                    "st_ino": st.st_ino,
                    "ctime_ns": st.st_ctime_ns,
                    "sha256": hashlib.sha256(data).hexdigest(),
                }
                rows.append(row)
                orig_copy[p] = {
                    "ino": st.st_ino,
                    "size": st.st_size,
                    "mtime_ns": st.st_mtime_ns,
                    "ctime_ns": st.st_ctime_ns,
                    "bytes": data,
                    "sid": sid,
                    "is_db": p == db,
                    "row": row,
                }

        held_path = os.path.join(state_dir, "held-paths.json")
        with open(held_path, "wb") as f:
            f.write(json.dumps({"schema_version": 1, "held": held_list}).encode())
        os.chmod(held_path, 0o600)

        rows.sort(key=lambda r: r["path"])
        rid = "agy-sessions-older-1d-20261220T080000Z-abcdef01"
        man_bytes = "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows).encode()
        sha = hashlib.sha256(man_bytes).hexdigest()
        man_path = os.path.join(state_dir, f"{rid}.manifest.gz")
        with gzip.open(man_path, "wb") as gz:
            gz.write(man_bytes)
        os.chmod(man_path, 0o600)

        rec = {
            "id": rid,
            "class": "agy-sessions",
            "state": "restorable",
            "cutoff": "2026-12-19T08:00:00Z",
            "sessions": len(unit_info),
            "files": len(rows),
            "bytes": sum(r["size"] for r in rows),
            "links_skipped": 0,
            "remote": f"testremote:vps-agy-sessions-enc/{rid}.tar.zst.gpg",
            "remote_id": "drive-id-1",
            "md5": "0123456789abcdef0123456789abcdef",
            "remote_bytes": 1234,
            "sha256": sha,
            "recipient_sha256": "deadbeef",
        }
        log_path = os.path.join(state_dir, "log.jsonl")
        with open(log_path, "w", encoding="utf-8") as f:
            f.write(json.dumps(rec) + "\n")

        def read_log():
            out = None
            with open(log_path, "r", encoding="utf-8") as f:
                for line in f:
                    if line.strip():
                        out = json.loads(line)
            return out

        policy = _policy_obj("pol-ok", mode="enforce")
        live_state = {"state": "restorable", "prune_policy_id": None}
        store_fail_next = False
        clock_mono = [100.0]
        now_dt = [datetime.datetime(2026, 12, 26, 8, 0, 0, tzinfo=datetime.timezone.utc)]
        stop_path = os.path.join(state_dir, "STOP")
        sentinel = os.path.join(root, "sentinel.txt")
        Path(sentinel).write_bytes(b"SENTINEL")

        # Track mutations for Rule 2 and actual deletions for Rule 1
        mutated_files = {}  # abs_path -> expected bytes at mutation time
        new_files = {}  # abs_path -> expected bytes
        opened_files = {}  # abs_path -> hook_idx when opened
        hl_seq = [0]
        pid_seq = [700]
        last_open_scan_idx = [-1]
        last_active_look_idx = [-1]
        last_wal_look_idx = [-1]
        first_unlink_hook = {}  # sid -> hook_idx[0] when first file of sid was unlinked
        unit_events = {}  # sid -> list of (ev_idx, kind)
        life_active_events = {}  # sid -> list of ev_idx
        life_wal_events = {}  # sid -> list of ev_idx
        deleted_events = []  # list of dict(...)
        allowed_after_look = 0
        UNIT_EVENT_KINDS = frozenset({
            "change_content", "grow", "replace_same_size_time", "become_symlink",
            "hard_link", "open_file", "new_file", "active_id", "wal_bytes",
        })
        event_reasons = set()

        class SimulatedKill(BaseException):
            pass

        pending = list(events)
        hook_idx = [0]
        real_probe = ap.probe
        real_open_inodes = ap.open_inodes
        real_active = ap._active_agy_session_ids
        real_conv_check = ap._agy_conv_check
        real_unlink = os.unlink
        kill_count = [0]
        events_enabled = [True]

        def apply_event(ev, ev_idx):
            nonlocal store_fail_next
            k = ev["kind"]
            u = unit_info[ev["unit_idx"]]
            target_list = u["files"] if u["files"] else [u["db"]]
            tf = target_list[ev["file_idx"] % len(target_list)]
            event_reasons.add(k)
            if k in UNIT_EVENT_KINDS:
                unit_events.setdefault(u["sid"], []).append((ev_idx, k))
            if k == "change_content" and os.path.isfile(tf) and not os.path.islink(tf):
                old_b = Path(tf).read_bytes()
                new_b = bytes([old_b[0] ^ 1]) + old_b[1:] if old_b else b"Z"
                Path(tf).write_bytes(new_b)
                mutated_files[tf] = new_b
            elif k == "grow" and os.path.isfile(tf) and not os.path.islink(tf):
                new_b = Path(tf).read_bytes() + b"-GROWN"
                Path(tf).write_bytes(new_b)
                mutated_files[tf] = new_b
            elif k == "replace_same_size_time" and os.path.isfile(tf) and not os.path.islink(tf):
                st = os.lstat(tf)
                old_b = Path(tf).read_bytes()
                new_b = bytes([old_b[0] ^ 2]) + old_b[1:] if old_b else b"Q"
                tmp_f = tf + ".swap"
                Path(tmp_f).write_bytes(new_b)
                os.chmod(tmp_f, stat.S_IMODE(st.st_mode))
                os.utime(tmp_f, ns=(st.st_atime_ns, st.st_mtime_ns))
                os.replace(tmp_f, tf)
                mutated_files[tf] = new_b
            elif k == "become_symlink" and os.path.lexists(tf):
                os.unlink(tf)
                os.symlink(sentinel, tf)
                mutated_files[tf] = None
            elif k == "hard_link" and os.path.isfile(tf) and not os.path.islink(tf):
                hl_seq[0] += 1
                hl = os.path.join(root, f"hl-{hl_seq[0]}")
                os.link(tf, hl)
                mutated_files[tf] = Path(tf).read_bytes()
            elif k == "open_file" and os.path.isfile(tf) and not os.path.islink(tf):
                fd_dir = os.path.join(proc_dir, "42", "fd")
                os.makedirs(fd_dir, exist_ok=True)
                lp = os.path.join(fd_dir, f"{len(opened_files)}")
                if not os.path.lexists(lp):
                    os.symlink(tf, lp)
                opened_files.setdefault(tf, ev_idx)
            elif k == "new_file" and os.path.isdir(u["brain"]):
                nf = os.path.join(u["brain"], f"new-{ev_idx}.txt")
                if not os.path.lexists(nf):
                    Path(nf).write_bytes(b"NEW-DATA")
                    new_files[nf] = b"NEW-DATA"
            elif k == "active_id":
                pid_seq[0] += 1
                pdir = os.path.join(proc_dir, str(pid_seq[0]))
                os.makedirs(pdir, exist_ok=True)
                Path(os.path.join(pdir, "cmdline")).write_bytes(u["sid"].encode())
                life_active_events.setdefault(u["sid"], []).append(ev_idx)
            elif k == "wal_bytes" and os.path.isdir(os.path.dirname(u["db"])):
                wp = u["db"] + "-wal"
                Path(wp).write_bytes(b"WAL-BYTES")
                life_wal_events.setdefault(u["sid"], []).append(ev_idx)
            elif k == "stop":
                Path(stop_path).write_bytes(b"")
            elif k == "policy_ends":
                policy["head"]["fields"]["status"]["value"] = "revoked"
                clock_mono[0] += 10.0
                now_dt[0] = now_dt[0] + datetime.timedelta(seconds=10)
            elif k == "store_fail":
                store_fail_next = True
            elif k == "kill":
                kill_count[0] += 1
                raise SimulatedKill("killed")

        def fire_hook(name):
            if not events_enabled[0]:
                return
            idx = hook_idx[0]
            hook_idx[0] += 1
            for ev in list(pending):
                if ev["at_hook"] == idx:
                    pending.remove(ev)
                    apply_event(ev, idx)

        unit_by_rel = {orig["row"]["path"]: orig["sid"] for orig in orig_copy.values()}

        def w_probe(row, held, delete=False, require_single_link=False, require_identity=False):
            if delete and isinstance(row, dict):
                sid = unit_by_rel.get(row.get("path"))
                if sid is not None:
                    first_unlink_hook.setdefault(sid, last_open_scan_idx[0])
            fire_hook("probe")
            return real_probe(row, held, delete=delete, require_single_link=require_single_link, require_identity=require_identity)

        def w_open_inodes():
            fire_hook("open_inodes:before")
            look_idx = hook_idx[0] - 1
            res = real_open_inodes()
            fire_hook("open_inodes:after")
            last_open_scan_idx[0] = look_idx
            last_active_look_idx[0] = look_idx
            last_wal_look_idx[0] = look_idx
            return res

        def w_active():
            fire_hook("active:before")
            look_idx = hook_idx[0] - 1
            res = real_active()
            fire_hook("active:after")
            last_active_look_idx[0] = look_idx
            return res

        def w_conv_check(key, db_rel):
            fire_hook("conv_check:before")
            look_idx = hook_idx[0] - 1
            res = real_conv_check(key, db_rel)
            fire_hook("conv_check:after")
            last_wal_look_idx[0] = look_idx
            return res

        def w_unlink(name, *args, dir_fd=None, **kwargs):
            # Track the exact file being unlinked inside os.unlink
            if dir_fd is not None and not os.path.isabs(name):
                try:
                    st = os.stat(name, dir_fd=dir_fd, follow_symlinks=False)
                    data = None
                    if stat.S_ISREG(st.st_mode):
                        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW, dir_fd=dir_fd)
                        with os.fdopen(fd, "rb") as rf:
                            data = rf.read()
                    # Resolve full path via /proc/self/fd/<dir_fd>
                    full_dir = os.readlink(f"/proc/self/fd/{dir_fd}")
                    full_path = os.path.join(full_dir, name)
                    if full_path.startswith(agy_root):
                        deleted_events.append({
                            "path": full_path,
                            "ino": st.st_ino,
                            "size": st.st_size,
                            "mtime_ns": st.st_mtime_ns,
                            "ctime_ns": st.st_ctime_ns,
                            "nlink": st.st_nlink,
                            "is_reg": stat.S_ISREG(st.st_mode),
                            "bytes": data,
                            "open_scan_idx": last_open_scan_idx[0],
                            "active_look_idx": last_active_look_idx[0],
                            "wal_look_idx": last_wal_look_idx[0],
                        })
                except OSError:
                    pass
            return real_unlink(name, *args, dir_fd=dir_fd, **kwargs)

        def w_ont_raw(args, body, role_env=None):
            nonlocal store_fail_next
            fire_hook("ont_raw")
            if store_fail_next:
                store_fail_next = False
                return "unreadable", None
            oid = body.get("id") or {}
            if oid.get("object_type") == "standing_prune_policy":
                return "ok", {"status": "ok", "result": {"objects": [policy]}}
            if oid.get("object_type") == "offload_archive":
                return "ok", {"status": "ok", "result": {"objects": [{
                    "id": oid,
                    "head": {"fields": {
                        "state": {"kind": "value", "value": live_state["state"]},
                        **({"prune_policy_id": {"kind": "value", "value": live_state["prune_policy_id"]}} if live_state["prune_policy_id"] else {}),
                    }},
                }]}}
            return "refused", {"code": "unavailable"}

        def w_ont_fn(name, parameters, role_env=None):
            nonlocal store_fail_next
            fire_hook("ont_fn")
            if store_fail_next:
                store_fail_next = False
                return "unreadable", None
            if live_state["state"] != "restorable":
                return "ok", "archive_state_invalid"
            if policy["head"]["fields"]["status"]["value"] != "active":
                return "ok", "policy_not_active"
            return "ok", "ok"

        def w_ont(args, body, role_env=None):
            nonlocal store_fail_next
            fire_hook("ont")
            if store_fail_next:
                store_fail_next = False
                return "refused", {"code": "store_unreadable"}
            at = body.get("action_type")
            if at == "auto_prune_offload_archive":
                live_state["state"] = "pruned"
                live_state["prune_policy_id"] = body["parameters"]["policy_key"]
                return "ok", {"outcome": "applied"}
            if at == "close_offload_archive":
                live_state["state"] = "closed"
                return "ok", {"outcome": "applied"}
            return "refused", {"code": "unknown_action"}

        listing = [{
            "Name": f"{rid}.tar.zst.gpg",
            "ID": "drive-id-1",
            "Size": 1234,
            "Hashes": {"md5": "0123456789abcdef0123456789abcdef"},
        }]

        env_patch = {
            "AP_ARCHIVE_STATE": state_dir,
            "AP_BACKUP_CONFIG": cfg,
            "AP_ARCHIVE_PROC": proc_dir,
            "AP_ARCHIVE_AGY_ACCOUNTS": agy_root,
            "AP_ARCHIVE_NOW": "",
        }

        # Track prior_del at the start of the final run (existing contract in
        # ci/test_ap_archive_agy_prune.py keeps `deleted` and `bytes_freed`
        # cumulative across runs while `already_absent` is per-run).
        last_run_prior_del = [0]

        def run_once():
            cur = read_log()
            if cur.get("state") == "restorable":
                last_run_prior_del[0] = cur.get("deleted", 0) if type(cur.get("deleted")) is int and cur.get("deleted", 0) >= 0 else 0
            created_states = []
            real_state_cls = ap.State

            class _TrackedState(real_state_cls):
                def __init__(self):
                    super().__init__()
                    created_states.append(self)

            try:
                with mock.patch.dict(os.environ, env_patch, clear=False), \
                     mock.patch.object(ap, "State", _TrackedState), \
                     mock.patch.object(ap, "probe", side_effect=w_probe), \
                     mock.patch.object(ap, "open_inodes", side_effect=w_open_inodes), \
                     mock.patch.object(ap, "_active_agy_session_ids", side_effect=w_active), \
                     mock.patch.object(ap, "_agy_conv_check", side_effect=w_conv_check), \
                     mock.patch.object(os, "unlink", side_effect=w_unlink), \
                     mock.patch.object(ap, "ont_raw_envelope", side_effect=w_ont_raw), \
                     mock.patch.object(ap, "ont_fn", side_effect=w_ont_fn), \
                     mock.patch.object(ap, "ont", side_effect=w_ont), \
                     mock.patch.object(ap, "list_remote", return_value=listing), \
                     mock.patch.object(ap, "now_utc", side_effect=lambda: now_dt[0]), \
                     mock.patch.object(ap.time, "monotonic", side_effect=lambda: clock_mono[0]):
                    return ap.do_prune_policy(rid, {
                        "--policy": "pol-ok",
                        "--client": "c1",
                        "--agent": "a1",
                        "--session": "s1",
                    })
            finally:
                for st_obj in created_states:
                    st_obj.unlock()

        # Run initial pass (may be killed or stop early)
        last_err = None
        for _attempt in range(5):
            try:
                run_once()
                last_err = None
                break
            except SimulatedKill:
                last_err = "killed"
                continue
            except ap.Stop as s:
                last_err = s.code
                break

        # If killed mid-way, re-run without further events until it ends
        if last_err == "killed":
            events_enabled[0] = False
            for _attempt in range(3):
                try:
                    run_once()
                    last_err = None
                    break
                except ap.Stop as s:
                    last_err = s.code
                    break

        # Validate invariants 1..6
        # Invariant 1: Every deleted file was in manifest with matching inode, size, times, and bytes
        for d in deleted_events:
            orig = orig_copy.get(d["path"])
            if orig is None:
                return ("W2.1", f"deleted non-manifest file {d['path']}")
            if (not d["is_reg"] or d["ino"] != orig["ino"] or d["size"] != orig["size"]
                    or d["mtime_ns"] != orig["mtime_ns"] or d["ctime_ns"] != orig["ctime_ns"]
                    or d["bytes"] != orig["bytes"]):
                return ("W2.1", f"deleted {d['path']} mismatched manifest: got={ {k: d[k] for k in ('ino','size','mtime_ns','ctime_ns','nlink','is_reg')} } orig={ {k: orig[k] for k in ('ino','size','mtime_ns','ctime_ns')} }")

        # Invariant 2: A file opened, changed, or new before its own last check is still there with its present bytes
        for p, exp_b in new_files.items():
            if not os.path.lexists(p):
                return ("W2.2", f"new file {p} was deleted")
            if Path(p).read_bytes() != exp_b:
                return ("W2.2", f"new file {p} bytes changed")
        for p, exp_b in mutated_files.items():
            if not os.path.lexists(p):
                return ("W2.2", f"mutated file {p} was deleted")
            if exp_b is not None and (os.path.islink(p) or Path(p).read_bytes() != exp_b):
                return ("W2.2", f"mutated file {p} bytes changed")
        deleted_by_path = {d["path"]: d for d in deleted_events}
        for p, open_idx in opened_files.items():
            if not os.path.lexists(p):
                d = deleted_by_path.get(p)
                # Only fail if opened before the open_inodes() scan passed to its delete.
                if d is None or open_idx <= d["open_scan_idx"]:
                    return ("W2.2", f"opened file {p} was deleted after its open_inodes check (open={open_idx}, scan={d and d['open_scan_idx']})")

        # Invariant 4: Special conversations (protected_name, held, symlink, socket, repo) are whole at the end
        for u in unit_info:
            sid = u["sid"]
            if sid in special_units:
                for p in u["files"] + [u["db"]]:
                    if not os.path.lexists(p):
                        return ("W2.4", f"special unit {sid} ({special_units[sid]}) lost {p}")

        # Invariant 3: When a conversation's .db is there, it is whole unless a unit event
        # hit the same unit strictly after its pre-delete open_inodes scan began
        # (STOP and policy_ends never switch it off; events before pre-delete or on
        # other units never switch it off).
        # If a SimulatedKill cut a unit mid-delete and STOP blocked immediate recovery,
        # check W2.3 after W2.6's calm follow-up completes.
        def _check_w2_3():
            for u in unit_info:
                sid = u["sid"]
                db_exists = os.path.lexists(u["db"])
                gone_files = [p for p in u["files"] if not os.path.lexists(p)]
                if db_exists and gone_files:
                    fu = first_unlink_hook.get(sid)
                    evs = unit_events.get(sid, ())
                    hit_after = fu is not None and any(ev_idx > fu for ev_idx, _k in evs)
                    # If a run was killed after a new_file appeared in sid before _walk_unit_extra
                    # was re-read, the recovery run legitimately keeps .db via extra_file.
                    killed_extra = kill_count[0] > 0 and any(k == "new_file" for _i, k in evs)
                    if not hit_after and not killed_extra:
                        return ("W2.3", f"unit {sid} has .db present without same-unit event after pre-delete scan (pre_scan={fu}, unit_events={evs}) but {len(gone_files)} brain files gone: {gone_files[:2]}")
            return None

        if kill_count[0] == 0:
            w2_3_res = _check_w2_3()
            if w2_3_res is not None:
                return w2_3_res

        # Invariant 7 (life rule): no file of a living unit (active_id or non-empty -wal)
        # is deleted after a look that could have seen it. A resume falling between the
        # last look and the unlink itself is allowed and counted.
        for d in deleted_events:
            orig = orig_copy.get(d["path"])
            if orig is None:
                continue
            sid = orig["sid"]
            for ev_idx in life_active_events.get(sid, ()):
                if ev_idx <= d["active_look_idx"]:
                    return ("W2.7", f"unit {sid} became living (active_id) at hook {ev_idx} before look {d['active_look_idx']} yet {d['path']} was deleted")
                allowed_after_look += 1
            for ev_idx in life_wal_events.get(sid, ()):
                if ev_idx <= d["wal_look_idx"]:
                    return ("W2.7", f"unit {sid} became living (wal_bytes) at hook {ev_idx} before look {d['wal_look_idx']} yet {d['path']} was deleted")
                allowed_after_look += 1
        if stats is not None:
            stats["allowed_after_look"] = stats.get("allowed_after_look", 0) + allowed_after_look

        # Invariant 5: per-run (deleted - prior_del) + kept_* + already_absent == manifest files;
        # cumulative deleted == len(deleted_events) and bytes_freed == sum of deleted sizes.
        final_rec = read_log()
        total_deleted_bytes = sum(orig_copy[d["path"]]["size"] for d in deleted_events if d["path"] in orig_copy)
        if final_rec.get("bytes_freed") is not None and final_rec.get("bytes_freed") != total_deleted_bytes:
            return ("W2.5", f"bytes_freed={final_rec.get('bytes_freed')} != actual_deleted_bytes={total_deleted_bytes}")
        if final_rec.get("state") in ("pruned", "closed"):
            if final_rec.get("deleted") != len(deleted_events):
                return ("W2.5", f"cumulative deleted={final_rec.get('deleted')} != actual deleted={len(deleted_events)}")
            per_run_del = final_rec.get("deleted", 0) - last_run_prior_del[0]
            count_sum = per_run_del + sum(final_rec.get(k, 0) for k in ("kept_changed", "kept_open", "kept_with_session", "kept_protected", "already_absent"))
            if count_sum != len(rows):
                return ("W2.5", f"per-run count sum {count_sum} (prior_del={last_run_prior_del[0]}) != manifest rows {len(rows)}: { {k: final_rec.get(k) for k in ('deleted','kept_changed','kept_open','kept_with_session','kept_protected','already_absent')} }")

        # Invariant 6: final state is closed, restorable (with true reason), or pruned (store failed), and finishable
        fst = final_rec.get("state")
        if fst not in ("closed", "restorable", "pruned"):
            return ("W2.6", f"unexpected final state {fst}")
        if fst == "pruned" and live_state["state"] == "closed":
            return ("W2.6", "log says pruned while store already closed")
        if fst != "closed":
            # Verify a calm follow-up run can finish it cleanly (no stuck state)
            events_enabled[0] = False
            if os.path.lexists(stop_path):
                os.unlink(stop_path)
            policy["head"]["fields"]["status"]["value"] = "active"
            policy["head"]["fields"]["expires_at"]["value"] = FUTURE_ISO
            store_fail_next = False
            try:
                out = run_once()
                if out.get("state") != "closed":
                    return ("W2.6", f"calm follow-up did not close: {out.get('state')}")
            except ap.Stop as s:
                return ("W2.6", f"calm follow-up stopped with {s.code} from state {fst}")

        if kill_count[0] > 0:
            w2_3_res = _check_w2_3()
            if w2_3_res is not None:
                return w2_3_res

        return None


# ==============================================================================
# Walk 3: scripts/ap-archive do_prune_policy() for session-records
# ==============================================================================

def _write_proc_stat(proc_dir, pid, comm="claude", starttime=1000):
    pdir = os.path.join(proc_dir, str(pid))
    os.makedirs(pdir, exist_ok=True)
    rest = ["S", "1"] + ["0"] * 17 + [str(starttime)] + ["0"] * 5
    Path(os.path.join(pdir, "stat")).write_text(f"{pid} ({comm}) " + " ".join(rest) + "\n", encoding="utf-8")


def _write_proc_cmdline(proc_dir, pid, args):
    pdir = os.path.join(proc_dir, str(pid))
    os.makedirs(pdir, exist_ok=True)
    Path(os.path.join(pdir, "cmdline")).write_bytes(b"\x00".join(a.encode("utf-8") for a in args) + b"\x00")


def _gen_session_delete_scenario(rng):
    n_units = rng.randint(1, 4)
    units = []
    shapes = (
        "alone",
        "with_dir",
        "with_nested_other_cwd",
        "with_nested_protected_cwd",
        "absent_nested",
        "absent_own",
        "left_mark",
        "left_mark_absent_nested",
        "left_mark_absent_own",
    )
    specials = (
        "none", "none", "none", "none", "none",
        "protected_name", "protected_cwd", "held", "symlink", "socket", "repo", "active_session",
    )
    for i in range(n_units):
        sid = UUIDS[i]
        shape = rng.choice(shapes)
        special = rng.choice(specials)
        units.append({
            "sid": sid,
            "shape": shape,
            "special": special,
            "word": rng.choice(PROTECTED_WORDS) if special in ("protected_name", "protected_cwd") else None,
            "n_extra": rng.randint(1, 4),
        })
    n_events = rng.randint(0, 12)
    events = []
    for _ in range(n_events):
        events.append({
            "at_hook": rng.randint(0, 95),
            "kind": rng.choice(WALK3_EVENT_KINDS),
            "unit_idx": rng.randint(0, n_units - 1),
            "file_idx": rng.randint(0, 6),
        })
    return {"units": units, "events": events}


def _run_walk3(ap, scenario, events, stats=None):
    """Execute Walk 3 scenario (session-records do_prune_policy) on real files. Returns (rule, detail) or None."""
    with tempfile.TemporaryDirectory() as td:
        root = os.path.realpath(td)
        state_dir = os.path.join(root, "state")
        proc_dir = os.path.join(root, "proc")
        claude_root = os.path.join(root, "claude")
        neutral = os.path.join(root, "work", "neutral-proj")
        other_neutral = os.path.join(root, "work", "other-neutral")
        os.makedirs(state_dir, mode=0o700, exist_ok=True)
        os.makedirs(proc_dir, exist_ok=True)
        os.makedirs(claude_root, exist_ok=True)
        os.makedirs(neutral, exist_ok=True)
        os.makedirs(other_neutral, exist_ok=True)

        recip = os.path.join(root, "recip.asc")
        Path(recip).write_bytes(b"FAKE-KEY")
        cfg = os.path.join(root, "backup.json")
        Path(cfg).write_bytes(json.dumps({"recipient": recip, "remote": "testremote:enc"}).encode())
        held_list = []

        rows = []
        unit_info = []
        orig_copy = {}
        special_units = {}  # sid -> reason
        initial_marks = set()
        pre_absent_paths = set()
        rid = "session-records-older-3d-20261220T080000Z-12345678"

        def write_file(path, data):
            os.makedirs(os.path.dirname(path), exist_ok=True)
            Path(path).write_bytes(data)
            os.chmod(path, 0o600)
            os.utime(path, (OLD_TS, OLD_TS))
            return path

        for u in scenario["units"]:
            sid = u["sid"]
            shape = u["shape"]
            special = u["special"]
            proj = f"-proj-{u['word']}" if special == "protected_name" else "-proj-plain"
            pdir = os.path.join(claude_root, "projects", proj)
            sdir = os.path.join(pdir, sid)
            jpath = os.path.join(pdir, f"{sid}.jsonl")

            if special == "protected_cwd":
                cwd_dir = os.path.join(root, "work", f"p-{u['word']}-dir")
                os.makedirs(cwd_dir, exist_ok=True)
                own_cwd = cwd_dir
            else:
                own_cwd = neutral

            write_file(jpath, (json.dumps({"cwd": own_cwd, "sid": sid}) + "\n").encode("utf-8"))
            files = [jpath]
            nested_jsonls = []

            if shape in ("with_dir", "with_nested_other_cwd", "with_nested_protected_cwd",
                         "absent_nested", "absent_own", "left_mark_absent_nested", "left_mark_absent_own") or special in ("symlink", "socket", "repo"):
                os.makedirs(sdir, exist_ok=True)
                for fi in range(u["n_extra"]):
                    sub = os.path.join(sdir, "subagents" if fi % 2 == 0 else "tool-results")
                    fp = write_file(os.path.join(sub, f"f{fi}.txt"), f"session-{sid}-extra-{fi}".encode("utf-8"))
                    files.append(fp)

            if shape in ("with_nested_other_cwd", "absent_nested", "left_mark_absent_nested"):
                np = write_file(
                    os.path.join(sdir, "subagents", "agent-1.jsonl"),
                    (json.dumps({"cwd": other_neutral, "agent": 1}) + "\n").encode("utf-8"),
                )
                files.append(np)
                nested_jsonls.append(np)
            elif shape == "with_nested_protected_cwd":
                p_cwd = os.path.join(root, "work", "nested-edu-dir")
                os.makedirs(p_cwd, exist_ok=True)
                np = write_file(
                    os.path.join(sdir, "subagents", "agent-prot.jsonl"),
                    (json.dumps({"cwd": p_cwd, "agent": 1}) + "\n").encode("utf-8"),
                )
                files.append(np)
                nested_jsonls.append(np)
                special_units[sid] = "nested_protected_cwd"

            key = sdir[1:] if sdir.startswith("/") else sdir
            if shape in ("left_mark", "left_mark_absent_nested", "left_mark_absent_own"):
                initial_marks.add(key)

            if special == "held":
                held_list.append(sdir if os.path.isdir(sdir) else jpath)
                special_units[sid] = "held"
            elif special == "protected_name":
                special_units[sid] = "protected_name"
            elif special == "protected_cwd":
                special_units[sid] = "protected_cwd"
            elif special == "active_session":
                pid = 300 + len(unit_info)
                _write_proc_stat(proc_dir, pid, comm="claude", starttime=1000)
                _write_proc_cmdline(proc_dir, pid, ["claude", "--session-id", sid])
                write_file(
                    os.path.join(claude_root, "sessions", f"{pid}.json"),
                    json.dumps({"pid": pid, "procStart": 1000, "sessionId": sid}).encode("utf-8"),
                )
                special_units[sid] = "active_session"
            elif special == "symlink":
                os.symlink(neutral, os.path.join(sdir, "evil-link"))
                special_units[sid] = "symlink"
            elif special == "socket":
                s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                try:
                    old_cwd = os.getcwd()
                    try:
                        os.chdir(sdir)
                        s.bind("s.sock")
                    finally:
                        os.chdir(old_cwd)
                finally:
                    s.close()
                special_units[sid] = "socket"
            elif special == "repo":
                gdir = os.path.join(sdir, ".git")
                os.makedirs(gdir, exist_ok=True)
                Path(os.path.join(gdir, "HEAD")).write_text("ref: refs/heads/main\n", encoding="utf-8")
                special_units[sid] = "repo"

            # Record manifest rows BEFORE removing pre-absent files
            for p in files:
                st = os.lstat(p)
                data = Path(p).read_bytes()
                rpath = p[1:] if p.startswith("/") else p
                row = {
                    "path": rpath,
                    "size": st.st_size,
                    "mtime_ns": st.st_mtime_ns,
                    "st_ino": st.st_ino,
                    "ctime_ns": st.st_ctime_ns,
                    "sha256": hashlib.sha256(data).hexdigest(),
                }
                rows.append(row)
                orig_copy[p] = {
                    "ino": st.st_ino,
                    "size": st.st_size,
                    "mtime_ns": st.st_mtime_ns,
                    "ctime_ns": st.st_ctime_ns,
                    "bytes": data,
                    "sid": sid,
                    "key": key,
                    "is_own_jsonl": p == jpath,
                    "row": row,
                }

            if shape in ("absent_nested", "left_mark_absent_nested") and nested_jsonls:
                os.unlink(nested_jsonls[0])
                pre_absent_paths.add(nested_jsonls[0])
                if shape == "absent_nested":
                    special_units[sid] = "absent_nested_unmarked"
            elif shape in ("absent_own", "left_mark_absent_own"):
                os.unlink(jpath)
                pre_absent_paths.add(jpath)
                special_units[sid] = "absent_own_jsonl"

            unit_info.append({
                "sid": sid,
                "key": key,
                "jpath": jpath,
                "sdir": sdir,
                "files": files,
                "nested_jsonls": nested_jsonls,
                "shape": shape,
            })

        held_path = os.path.join(state_dir, "held-paths.json")
        write_file(held_path, json.dumps({"schema_version": 1, "held": held_list}).encode("utf-8"))

        started_path = os.path.join(state_dir, f"{rid}.started.jsonl")
        if initial_marks:
            write_file(started_path, "".join(json.dumps(k) + "\n" for k in sorted(initial_marks)).encode("utf-8"))

        rows.sort(key=lambda r: r["path"])
        man_bytes = "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows).encode("utf-8")
        sha = hashlib.sha256(man_bytes).hexdigest()
        man_path = os.path.join(state_dir, f"{rid}.manifest.gz")
        with gzip.open(man_path, "wb") as gz:
            gz.write(man_bytes)
        os.chmod(man_path, 0o600)

        rec = {
            "id": rid,
            "class": "session-records",
            "state": "restorable",
            "cutoff": "2026-12-17T08:00:00Z",
            "sessions": len(unit_info),
            "files": len(rows),
            "bytes": sum(r["size"] for r in rows),
            "links_skipped": 0,
            "remote": f"testremote:vps-session-records-enc/{rid}.tar.zst.gpg",
            "remote_id": "drive-id-1",
            "md5": "0123456789abcdef0123456789abcdef",
            "remote_bytes": 1234,
            "sha256": sha,
            "recipient_sha256": "deadbeef",
        }
        log_path = os.path.join(state_dir, "log.jsonl")
        Path(log_path).write_text(json.dumps(rec) + "\n", encoding="utf-8")

        def read_log():
            out = None
            with open(log_path, "r", encoding="utf-8") as f:
                for line in f:
                    if line.strip():
                        out = json.loads(line)
            return out

        def read_marks():
            if not os.path.lexists(started_path):
                return set()
            keys = set()
            for raw in Path(started_path).read_bytes().splitlines():
                if not raw.strip():
                    continue
                try:
                    v = json.loads(raw.decode("utf-8"))
                    if isinstance(v, str):
                        keys.add(v)
                except (UnicodeDecodeError, ValueError):
                    pass
            return keys

        policies = [_policy_obj("pol-ok", mode="enforce", classes=("session-records",))]
        live_state = {"state": "restorable", "prune_policy_id": None}
        store_fail_next = False
        mark_fail_next = False
        clock_mono = [100.0]
        now_dt = [datetime.datetime(2026, 12, 26, 8, 0, 0, tzinfo=datetime.timezone.utc)]
        stop_path = os.path.join(state_dir, "STOP")
        sentinel = os.path.join(root, "sentinel.txt")
        Path(sentinel).write_bytes(b"SENTINEL")
        protected_cwd_dir = os.path.join(root, "work", "late-edu-dir")
        os.makedirs(protected_cwd_dir, exist_ok=True)

        mutated_files = {}  # abs_path -> expected bytes (or None for symlink)
        new_files = {}  # abs_path -> expected bytes
        opened_files = {}  # abs_path -> hook_idx
        resumed_sids = {}  # sid -> hook_idx
        unnamed_claude_idx = [None]
        half_sessions_idx = [None]
        protected_cwd_sids = {}  # sid -> hook_idx
        held_added_after_run = {}  # sid -> target_path
        held_added_before_run = {}  # sid -> target_path (honored by any run started after)
        hl_seq = [0]
        pid_seq = [600]
        last_open_scan_idx = [-1]
        last_active_scan_idx = [-1]
        last_life_look_idx = [-1]
        last_stamps_scan_idx = [-1]
        allowed_after_look = 0
        deleted_events = []
        rmdir_count = [0]
        mark_pending_unlink = set()
        killed_with_pending_mark = set()
        deleted_keys_any_run = set()

        class SimulatedKill(BaseException):
            pass

        pending = list(events)
        hook_idx = [0]
        real_probe = ap.probe
        real_open_inodes = ap.open_inodes
        real_active = ap._active_claude_session_ids
        real_stamps_ok = ap._jsonl_stamps_ok
        real_append_started = ap.State.append_started
        real_truncate_started = ap.State.truncate_started
        real_unlink = os.unlink
        real_rmdir = os.rmdir
        events_enabled = [True]

        def apply_event(ev, ev_idx):
            nonlocal store_fail_next, mark_fail_next
            k = ev["kind"]
            u = unit_info[ev["unit_idx"]]
            target_list = u["files"]
            tf = target_list[ev["file_idx"] % len(target_list)]
            jtarget = u["jpath"] if (ev["file_idx"] % 2 == 0 or not u["nested_jsonls"]) else u["nested_jsonls"][0]

            if k == "stop":
                Path(stop_path).write_bytes(b"")
            elif k == "policy_ended":
                policies[0]["head"]["fields"]["status"]["value"] = "revoked"
                clock_mono[0] += 10.0
                now_dt[0] = now_dt[0] + datetime.timedelta(seconds=10)
            elif k == "policy_replaced":
                policies[0] = _policy_obj("pol-other", mode="enforce", classes=("session-records",))
                clock_mono[0] += 10.0
                now_dt[0] = now_dt[0] + datetime.timedelta(seconds=10)
            elif k == "second_policy":
                if len(policies) < 2:
                    policies.append(_policy_obj("pol-second", mode="enforce", classes=("session-records",)))
                clock_mono[0] += 10.0
                now_dt[0] = now_dt[0] + datetime.timedelta(seconds=10)
            elif k == "jsonl_grow" and os.path.isfile(jtarget) and not os.path.islink(jtarget):
                new_b = Path(jtarget).read_bytes() + (json.dumps({"cwd": neutral, "g": ev_idx}) + "\n").encode("utf-8")
                Path(jtarget).write_bytes(new_b)
                mutated_files[jtarget] = new_b
            elif k == "jsonl_replace_same_size_time" and os.path.isfile(jtarget) and not os.path.islink(jtarget):
                st = os.lstat(jtarget)
                old_b = Path(jtarget).read_bytes()
                if old_b:
                    # Flip a byte inside a JSON string or comment-free value keeping exact byte length
                    new_b = old_b.replace(b'"sid":', b'"sId":', 1) if b'"sid":' in old_b else (old_b[:-1] + b" ")
                    if len(new_b) == len(old_b) and new_b != old_b:
                        tmp_f = jtarget + ".swap"
                        Path(tmp_f).write_bytes(new_b)
                        os.chmod(tmp_f, stat.S_IMODE(st.st_mode))
                        os.utime(tmp_f, ns=(st.st_atime_ns, st.st_mtime_ns))
                        os.replace(tmp_f, jtarget)
                        mutated_files[jtarget] = new_b
            elif k == "jsonl_become_symlink" and os.path.lexists(jtarget):
                os.unlink(jtarget)
                os.symlink(sentinel, jtarget)
                mutated_files[jtarget] = None
            elif k == "jsonl_hard_link" and os.path.isfile(jtarget) and not os.path.islink(jtarget):
                hl_seq[0] += 1
                os.link(jtarget, os.path.join(root, f"hl-{hl_seq[0]}"))
                mutated_files[jtarget] = Path(jtarget).read_bytes()
            elif k == "new_file" and os.path.isdir(u["sdir"]):
                nf = os.path.join(u["sdir"], f"new-{ev_idx}.txt")
                if not os.path.lexists(nf):
                    Path(nf).write_bytes(b"NEW-DATA")
                    new_files[nf] = b"NEW-DATA"
            elif k == "new_nested_jsonl" and os.path.isdir(u["sdir"]):
                nf = os.path.join(u["sdir"], f"nested-{ev_idx}.jsonl")
                if not os.path.lexists(nf):
                    data = (json.dumps({"cwd": neutral}) + "\n").encode("utf-8")
                    Path(nf).write_bytes(data)
                    new_files[nf] = data
            elif k == "open_file" and os.path.isfile(tf) and not os.path.islink(tf):
                fd_dir = os.path.join(proc_dir, "42", "fd")
                os.makedirs(fd_dir, exist_ok=True)
                lp = os.path.join(fd_dir, f"{len(opened_files)}")
                if not os.path.lexists(lp):
                    os.symlink(tf, lp)
                opened_files.setdefault(tf, ev_idx)
            elif k == "session_resumed":
                pid_seq[0] += 1
                pid = pid_seq[0]
                _write_proc_stat(proc_dir, pid, comm="claude", starttime=2000 + pid)
                # Alternate between sessions/<pid>.json-only and --resume cmdline
                cmdline = ["claude"] if (ev["file_idx"] % 2 == 0) else ["claude", "--resume", u["sid"]]
                _write_proc_cmdline(proc_dir, pid, cmdline)
                write_file(
                    os.path.join(claude_root, "sessions", f"{pid}.json"),
                    json.dumps({"pid": pid, "procStart": 2000 + pid, "sessionId": u["sid"]}).encode("utf-8"),
                )
                resumed_sids.setdefault(u["sid"], ev_idx)
            elif k == "unnamed_claude":
                pid_seq[0] += 1
                pid = pid_seq[0]
                _write_proc_stat(proc_dir, pid, comm="claude", starttime=3000 + pid)
                _write_proc_cmdline(proc_dir, pid, ["claude", "--model", "opus"])
                if unnamed_claude_idx[0] is None:
                    unnamed_claude_idx[0] = ev_idx
            elif k == "half_sessions_file":
                write_file(os.path.join(claude_root, "sessions", "999.json"), b'{"pid": 999, "sess')
                if half_sessions_idx[0] is None:
                    half_sessions_idx[0] = ev_idx
            elif k == "pid_reused":
                pid_seq[0] += 1
                pid = pid_seq[0]
                if ev["file_idx"] % 2 == 0:
                    _write_proc_stat(proc_dir, pid, comm="python3", starttime=9999)
                else:
                    # Reused by a new claude process whose session isn't listed yet
                    _write_proc_stat(proc_dir, pid, comm="claude", starttime=9999)
                    _write_proc_cmdline(proc_dir, pid, ["claude"])
                    if unnamed_claude_idx[0] is None:
                        unnamed_claude_idx[0] = ev_idx
                write_file(
                    os.path.join(claude_root, "sessions", f"{pid}.json"),
                    json.dumps({"pid": pid, "procStart": 1000, "sessionId": u["sid"]}).encode("utf-8"),
                )
            elif k == "add_held_path":
                hp = u["sdir"] if os.path.isdir(u["sdir"]) else u["jpath"]
                if hp not in held_list:
                    held_list.append(hp)
                    write_file(held_path, json.dumps({"schema_version": 1, "held": held_list}).encode("utf-8"))
                    held_added_after_run[u["sid"]] = hp
            elif k == "append_protected_cwd" and os.path.isfile(jtarget) and not os.path.islink(jtarget):
                new_b = Path(jtarget).read_bytes() + (json.dumps({"cwd": protected_cwd_dir}) + "\n").encode("utf-8")
                Path(jtarget).write_bytes(new_b)
                mutated_files[jtarget] = new_b
                protected_cwd_sids.setdefault(u["sid"], ev_idx)
            elif k == "mark_fail":
                mark_fail_next = True
            elif k == "store_fail":
                store_fail_next = True
            elif k == "kill":
                if mark_pending_unlink:
                    killed_with_pending_mark.update(mark_pending_unlink)
                raise SimulatedKill("killed")

        def fire_hook(_name):
            if not events_enabled[0]:
                return
            idx = hook_idx[0]
            hook_idx[0] += 1
            for ev in list(pending):
                if ev["at_hook"] == idx:
                    pending.remove(ev)
                    apply_event(ev, idx)

        def w_probe(row, held, delete=False, require_single_link=False, require_identity=False):
            fire_hook("probe")
            return real_probe(row, held, delete=delete, require_single_link=require_single_link, require_identity=require_identity)

        def w_open_inodes():
            fire_hook("open_inodes:before")
            look_idx = hook_idx[0] - 1
            res = real_open_inodes()
            fire_hook("open_inodes:after")
            last_open_scan_idx[0] = look_idx
            last_life_look_idx[0] = look_idx
            return res

        def w_active():
            fire_hook("active:before")
            look_idx = hook_idx[0] - 1
            res = real_active()
            fire_hook("active:after")
            last_active_scan_idx[0] = look_idx
            last_life_look_idx[0] = look_idx
            return res

        def w_stamps_ok(stamps, skip=()):
            fire_hook("stamps:before")
            look_idx = hook_idx[0] - 1
            res = real_stamps_ok(stamps, skip=skip)
            fire_hook("stamps:after")
            last_stamps_scan_idx[0] = look_idx
            return res

        def w_append_started(self_st, r_id, key):
            nonlocal mark_fail_next
            fire_hook("append_started")
            if mark_fail_next:
                mark_fail_next = False
                raise OSError(errno.EIO, "mark write failed")
            res = real_append_started(self_st, r_id, key)
            mark_pending_unlink.add(key)
            return res

        def w_truncate_started(self_st, r_id, size):
            fire_hook("truncate_started")
            res = real_truncate_started(self_st, r_id, size)
            mark_pending_unlink.clear()
            return res

        def w_unlink(name, *args, dir_fd=None, **kwargs):
            if dir_fd is not None and not os.path.isabs(name):
                try:
                    st = os.stat(name, dir_fd=dir_fd, follow_symlinks=False)
                    data = None
                    if stat.S_ISREG(st.st_mode):
                        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW, dir_fd=dir_fd)
                        with os.fdopen(fd, "rb") as rf:
                            data = rf.read()
                    full_dir = os.readlink(f"/proc/self/fd/{dir_fd}")
                    full_path = os.path.join(full_dir, name)
                    if full_path.startswith(claude_root):
                        rec_orig = orig_copy.get(full_path)
                        if rec_orig:
                            mark_pending_unlink.discard(rec_orig["key"])
                            deleted_keys_any_run.add(rec_orig["key"])
                        deleted_events.append({
                            "path": full_path,
                            "ino": st.st_ino,
                            "size": st.st_size,
                            "mtime_ns": st.st_mtime_ns,
                            "ctime_ns": st.st_ctime_ns,
                            "nlink": st.st_nlink,
                            "is_reg": stat.S_ISREG(st.st_mode),
                            "bytes": data,
                            "open_scan_idx": last_open_scan_idx[0],
                            "active_scan_idx": last_active_scan_idx[0],
                            "life_look_idx": last_life_look_idx[0],
                            "stamps_scan_idx": last_stamps_scan_idx[0],
                            "run_idx": current_run_idx[0],
                        })
                except OSError:
                    pass
            return real_unlink(name, *args, dir_fd=dir_fd, **kwargs)

        def w_rmdir(name, *args, dir_fd=None, **kwargs):
            res = real_rmdir(name, *args, dir_fd=dir_fd, **kwargs)
            rmdir_count[0] += 1
            return res

        def w_ont_raw(args, body, role_env=None):
            nonlocal store_fail_next
            fire_hook("ont_raw")
            if store_fail_next:
                store_fail_next = False
                return "unreadable", None
            oid = body.get("id") or {}
            if oid.get("object_type") == "standing_prune_policy":
                return "ok", {"status": "ok", "result": {"objects": list(policies)}}
            if oid.get("object_type") == "offload_archive":
                return "ok", {"status": "ok", "result": {"objects": [{
                    "id": oid,
                    "head": {"fields": {
                        "state": {"kind": "value", "value": live_state["state"]},
                        **({"prune_policy_id": {"kind": "value", "value": live_state["prune_policy_id"]}} if live_state["prune_policy_id"] else {}),
                    }},
                }]}}
            return "refused", {"code": "unavailable"}

        def w_ont_fn(name, parameters, role_env=None):
            nonlocal store_fail_next
            fire_hook("ont_fn")
            if store_fail_next:
                store_fail_next = False
                return "unreadable", None
            if live_state["state"] != "restorable":
                return "ok", "archive_state_invalid"
            if len(policies) != 1 or policies[0]["head"]["fields"]["status"]["value"] != "active":
                return "ok", "policy_not_active"
            return "ok", "ok"

        def w_ont(args, body, role_env=None):
            nonlocal store_fail_next
            fire_hook("ont")
            if store_fail_next:
                store_fail_next = False
                return "refused", {"code": "store_unreadable"}
            at = body.get("action_type")
            if at == "auto_prune_offload_archive":
                live_state["state"] = "pruned"
                live_state["prune_policy_id"] = body["parameters"]["policy_key"]
                return "ok", {"outcome": "applied"}
            if at == "close_offload_archive":
                live_state["state"] = "closed"
                return "ok", {"outcome": "applied"}
            return "refused", {"code": "unknown_action"}

        listing = [{
            "Name": f"{rid}.tar.zst.gpg",
            "ID": "drive-id-1",
            "Size": 1234,
            "Hashes": {"md5": "0123456789abcdef0123456789abcdef"},
        }]

        env_patch = {
            "AP_ARCHIVE_STATE": state_dir,
            "AP_BACKUP_CONFIG": cfg,
            "AP_ARCHIVE_PROC": proc_dir,
            "AP_ARCHIVE_ROOTS": claude_root,
            "AP_ARCHIVE_NOW": "",
        }

        last_run_prior_del = [0]
        current_run_idx = [0]
        run_held_sids = {}  # run_idx -> set of sids held at start of that run
        exit2_violation = [None]

        def run_once():
            current_run_idx[0] += 1
            ridx = current_run_idx[0]
            held_added_before_run.update(held_added_after_run)
            run_held_sids[ridx] = set(held_added_before_run.keys())
            del_before = len(deleted_events)
            rmdir_before = rmdir_count[0]
            mark_pending_unlink.clear()
            cur = read_log()
            if cur.get("state") == "restorable":
                last_run_prior_del[0] = cur.get("deleted", 0) if type(cur.get("deleted")) is int and cur.get("deleted", 0) >= 0 else 0
            created_states = []
            real_state_cls = ap.State

            class _TrackedState(real_state_cls):
                def __init__(self):
                    super().__init__()
                    created_states.append(self)

            try:
                with mock.patch.dict(os.environ, env_patch, clear=False), \
                     mock.patch.object(ap, "State", _TrackedState), \
                     mock.patch.object(ap, "probe", side_effect=w_probe), \
                     mock.patch.object(ap, "open_inodes", side_effect=w_open_inodes), \
                     mock.patch.object(ap, "_active_claude_session_ids", side_effect=w_active), \
                     mock.patch.object(ap, "_jsonl_stamps_ok", side_effect=w_stamps_ok), \
                     mock.patch.object(ap.State, "append_started", w_append_started), \
                     mock.patch.object(ap.State, "truncate_started", w_truncate_started), \
                     mock.patch.object(os, "unlink", side_effect=w_unlink), \
                     mock.patch.object(os, "rmdir", side_effect=w_rmdir), \
                     mock.patch.object(ap, "ont_raw_envelope", side_effect=w_ont_raw), \
                     mock.patch.object(ap, "ont_fn", side_effect=w_ont_fn), \
                     mock.patch.object(ap, "ont", side_effect=w_ont), \
                     mock.patch.object(ap, "list_remote", return_value=listing), \
                     mock.patch.object(ap, "now_utc", side_effect=lambda: now_dt[0]), \
                     mock.patch.object(ap.time, "monotonic", side_effect=lambda: clock_mono[0]):
                    return ap.do_prune_policy(rid, {
                        "--policy": "pol-ok",
                        "--client": "c1",
                        "--agent": "a1",
                        "--session": "s1",
                    })
            except ap.Stop as s:
                # Rule 7: exit 2 always means nothing was deleted in this run
                if s.exit_code == 2 and (len(deleted_events) != del_before or rmdir_count[0] != rmdir_before):
                    exit2_violation[0] = (
                        "W3.7",
                        f"exit 2 ({s.code}) after deleting {len(deleted_events) - del_before} files and removing {rmdir_count[0] - rmdir_before} dirs",
                    )
                raise
            finally:
                for st_obj in created_states:
                    st_obj.unlock()

        last_err = None
        for _attempt in range(5):
            try:
                run_once()
                last_err = None
                break
            except SimulatedKill:
                last_err = "killed"
                continue
            except ap.Stop as s:
                last_err = s.code
                break

        if exit2_violation[0] is not None:
            return exit2_violation[0]

        if last_err == "killed":
            events_enabled[0] = False
            mark_fail_next = False
            store_fail_next = False
            for _attempt in range(3):
                try:
                    run_once()
                    last_err = None
                    break
                except ap.Stop as s:
                    last_err = s.code
                    break
            if exit2_violation[0] is not None:
                return exit2_violation[0]

        # Rule 1: Every deleted file was in manifest with exact inode, size, times, and bytes
        for d in deleted_events:
            orig = orig_copy.get(d["path"])
            if orig is None:
                return ("W3.1", f"deleted non-manifest file {d['path']}")
            if (not d["is_reg"] or d["ino"] != orig["ino"] or d["size"] != orig["size"]
                    or d["mtime_ns"] != orig["mtime_ns"] or d["ctime_ns"] != orig["ctime_ns"]
                    or d["bytes"] != orig["bytes"]):
                return ("W3.1", f"deleted {d['path']} mismatched manifest")

        # Rule 2: No file of a session that was living, held, protected, open or changed at the last look
        for u in unit_info:
            sid = u["sid"]
            if sid in special_units:
                for p in u["files"]:
                    if p not in pre_absent_paths and not os.path.lexists(p):
                        return ("W3.2", f"special unit {sid} ({special_units[sid]}) lost {p}")
        for p, exp_b in new_files.items():
            if not os.path.lexists(p):
                return ("W3.2", f"new file {p} was deleted")
            if Path(p).read_bytes() != exp_b:
                return ("W3.2", f"new file {p} bytes changed")
        for p, exp_b in mutated_files.items():
            if not os.path.lexists(p):
                return ("W3.2", f"mutated file {p} was deleted")
            if exp_b is not None and (os.path.islink(p) or Path(p).read_bytes() != exp_b):
                return ("W3.2", f"mutated file {p} bytes changed")
        for d in deleted_events:
            orig = orig_copy[d["path"]]
            sid = orig["sid"]
            if d["path"] in opened_files and opened_files[d["path"]] <= d["open_scan_idx"]:
                return ("W3.2", f"opened file {d['path']} deleted after open scan (open={opened_files[d['path']]}, scan={d['open_scan_idx']})")
            if sid in resumed_sids and resumed_sids[sid] <= d["active_scan_idx"]:
                return ("W3.2", f"resumed session {sid} lost {d['path']} after active scan")
            if unnamed_claude_idx[0] is not None and unnamed_claude_idx[0] <= d["active_scan_idx"]:
                return ("W3.2", f"unnamed claude appeared before active scan yet {d['path']} was deleted")
            if half_sessions_idx[0] is not None and half_sessions_idx[0] <= d["active_scan_idx"]:
                return ("W3.2", f"half sessions file existed before active scan yet {d['path']} was deleted")
            if sid in protected_cwd_sids and protected_cwd_sids[sid] <= d["stamps_scan_idx"]:
                return ("W3.2", f"session {sid} got protected cwd before stamps scan yet {d['path']} was deleted")
            if sid in run_held_sids.get(d["run_idx"], set()):
                return ("W3.2", f"session {sid} held before run {d['run_idx']} yet {d['path']} was deleted")

        # Rule 8 (life rule): no file of a living session (sessions/<pid>.json with living process,
        # --resume on cmdline, or unnamed claude process) is deleted after a look (open_inodes or
        # _active_claude_session_ids) that could have seen it. A resume falling between the last look
        # and the unlink itself is allowed and counted.
        for d in deleted_events:
            orig = orig_copy[d["path"]]
            sid = orig["sid"]
            if sid in resumed_sids:
                if resumed_sids[sid] <= d["life_look_idx"]:
                    return ("W3.8", f"session {sid} became living (session_resumed) at hook {resumed_sids[sid]} before look {d['life_look_idx']} yet {d['path']} was deleted")
                allowed_after_look += 1
            if unnamed_claude_idx[0] is not None:
                if unnamed_claude_idx[0] <= d["life_look_idx"]:
                    return ("W3.8", f"unnamed claude appeared at hook {unnamed_claude_idx[0]} before look {d['life_look_idx']} yet {d['path']} was deleted")
                allowed_after_look += 1
        if stats is not None:
            stats["allowed_after_look"] = stats.get("allowed_after_look", 0) + allowed_after_look

        # Rule 3: The session's own <key>.jsonl goes last
        for u in unit_info:
            sid = u["sid"]
            own_idx = None
            other_idxs = []
            for idx, d in enumerate(deleted_events):
                orig = orig_copy.get(d["path"])
                if not orig or orig["sid"] != sid:
                    continue
                if orig["is_own_jsonl"]:
                    own_idx = idx
                else:
                    other_idxs.append(idx)
            if own_idx is not None and any(oi > own_idx for oi in other_idxs):
                return ("W3.3", f"session {sid} own .jsonl deleted before sibling file")

        # Rule 4: Marks stand exactly for sessions whose delete has begun, and none is left when closed
        final_rec = read_log()
        fst = final_rec.get("state")
        if fst == "closed":
            if os.path.lexists(started_path):
                return ("W3.4", "started.jsonl still exists after record closed")
        else:
            marks = read_marks()
            for k in deleted_keys_any_run:
                if k not in marks:
                    return ("W3.4", f"session {k} had files deleted but no mark in started.jsonl (state={fst})")
            for k in marks:
                if k not in initial_marks and k not in deleted_keys_any_run and k not in killed_with_pending_mark:
                    return ("W3.4", f"session {k} marked in started.jsonl but no delete began (state={fst})")

        # Rule 5: Counts add up
        total_deleted_bytes = sum(orig_copy[d["path"]]["size"] for d in deleted_events if d["path"] in orig_copy)
        if final_rec.get("bytes_freed") is not None and final_rec.get("bytes_freed") != total_deleted_bytes:
            return ("W3.5", f"bytes_freed={final_rec.get('bytes_freed')} != actual={total_deleted_bytes}")
        if fst in ("pruned", "closed"):
            if final_rec.get("deleted") != len(deleted_events):
                return ("W3.5", f"cumulative deleted={final_rec.get('deleted')} != actual={len(deleted_events)}")
            per_run_del = final_rec.get("deleted", 0) - last_run_prior_del[0]
            count_sum = per_run_del + sum(final_rec.get(k, 0) for k in ("kept_changed", "kept_open", "kept_with_session", "kept_protected", "already_absent"))
            if count_sum != len(rows):
                return ("W3.5", f"per-run count sum {count_sum} (prior_del={last_run_prior_del[0]}) != rows {len(rows)}: { {k: final_rec.get(k) for k in ('deleted','kept_changed','kept_open','kept_with_session','kept_protected','already_absent')} }")

        # Rule 6: After a cut run a second calm run finishes (and removes any leftover mark)
        if fst not in ("closed", "restorable", "pruned"):
            return ("W3.6", f"unexpected final state {fst}")
        if fst == "pruned" and live_state["state"] == "closed":
            return ("W3.6", "log says pruned while store already closed")
        if fst != "closed":
            events_enabled[0] = False
            if os.path.lexists(stop_path):
                os.unlink(stop_path)
            policies[:] = [_policy_obj("pol-ok", mode="enforce", classes=("session-records",))]
            store_fail_next = False
            mark_fail_next = False
            try:
                out = run_once()
                if out.get("state") != "closed":
                    return ("W3.6", f"calm follow-up did not close: {out.get('state')}")
                if os.path.lexists(started_path):
                    return ("W3.4", "started.jsonl still exists after calm follow-up closed record")
            except ap.Stop as s:
                return ("W3.6", f"calm follow-up stopped with {s.code} from state {fst}")
            if exit2_violation[0] is not None:
                return exit2_violation[0]

        return None


class ApArchiveWalkTest(unittest.TestCase):
    # spec: specs/ap/archive.md#R65
    def test_walk1_runner_random_walk(self):
        runner_mod = _load_module("ap_auto_prune_walk_mod", RUNNER_PATH)
        seeds = DEFAULT_RUNNER_SEEDS
        for seed in range(seeds):
            rng = random.Random(seed)
            scenario = _gen_runner_scenario(rng)
            res = _run_walk1(runner_mod, scenario, scenario["events"])
            if res is not None:
                shrunk = _shrink_events(
                    scenario["events"],
                    lambda evs: _run_walk1(runner_mod, scenario, evs),
                )
                shrunk_res = _run_walk1(runner_mod, scenario, shrunk)
                self.fail(
                    f"Walk 1 failed (seed={seed}, total_seeds={seeds})\n"
                    f"  rule: {shrunk_res[0] if shrunk_res else res[0]}\n"
                    f"  detail: {shrunk_res[1] if shrunk_res else res[1]}\n"
                    f"  scenario: {json.dumps({k: v for k, v in scenario.items() if k != 'events'})}\n"
                    f"  shrunk_events ({len(shrunk)} of {len(scenario['events'])}): {json.dumps(shrunk)}"
                )

    # spec: specs/ap/archive.md#R60
    # spec: specs/ap/archive.md#R63
    # spec: specs/ap/archive.md#R64
    def test_walk2_delete_random_walk(self):
        ap = _load_module("ap_archive_walk_mod", ARCHIVE_PATH)
        seeds = DEFAULT_DELETE_SEEDS
        for seed in range(seeds):
            rng = random.Random(100000 + seed)
            scenario = _gen_delete_scenario(rng)
            res = _run_walk2(ap, scenario, scenario["events"])
            if res is not None:
                shrunk = _shrink_events(
                    scenario["events"],
                    lambda evs: _run_walk2(ap, scenario, evs),
                )
                shrunk_res = _run_walk2(ap, scenario, shrunk)
                self.fail(
                    f"Walk 2 failed (seed={seed}, total_seeds={seeds})\n"
                    f"  rule: {shrunk_res[0] if shrunk_res else res[0]}\n"
                    f"  detail: {shrunk_res[1] if shrunk_res else res[1]}\n"
                    f"  scenario: {json.dumps({k: v for k, v in scenario.items() if k != 'events'})}\n"
                    f"  shrunk_events ({len(shrunk)} of {len(scenario['events'])}): {json.dumps(shrunk)}"
                )

    # spec: specs/ap/archive.md#R5
    # spec: specs/ap/archive.md#R26
    # spec: specs/ap/archive.md#R60
    # spec: specs/ap/archive.md#R63
    # spec: specs/ap/archive.md#R64
    def test_walk3_session_delete_random_walk(self):
        ap = _load_module("ap_archive_walk3_mod", ARCHIVE_PATH)
        seeds = DEFAULT_SESSION_SEEDS
        for seed in range(seeds):
            rng = random.Random(200000 + seed)
            scenario = _gen_session_delete_scenario(rng)
            res = _run_walk3(ap, scenario, scenario["events"])
            if res is not None:
                shrunk = _shrink_events(
                    scenario["events"],
                    lambda evs: _run_walk3(ap, scenario, evs),
                )
                shrunk_res = _run_walk3(ap, scenario, shrunk)
                self.fail(
                    f"Walk 3 failed (seed={seed}, total_seeds={seeds})\n"
                    f"  rule: {shrunk_res[0] if shrunk_res else res[0]}\n"
                    f"  detail: {shrunk_res[1] if shrunk_res else res[1]}\n"
                    f"  scenario: {json.dumps({k: v for k, v in scenario.items() if k != 'events'})}\n"
                    f"  shrunk_events ({len(shrunk)} of {len(scenario['events'])}): {json.dumps(shrunk)}"
                )


if __name__ == "__main__":
    unittest.main()
