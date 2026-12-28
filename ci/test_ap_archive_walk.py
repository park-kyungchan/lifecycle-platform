#!/usr/bin/env python3
"""Seeded random walks against scripts/ap-auto-prune (Walk 1) and do_prune_policy (Walk 2).

Specs: specs/ap/archive.md R60-R65.
Default seed counts fit well within 60 seconds together.
Override with AP_WALK_SCALE (e.g. 100), AP_WALK_SEEDS_RUNNER, or AP_WALK_SEEDS_DELETE.
"""
import contextlib
import datetime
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

def _seed_count(name, default):
    raw = os.environ.get(name)
    val = default if raw is None else int(raw)
    if val < 1:
        raise ValueError(f"{name} must be >= 1, got {val}")
    return val


SCALE = max(1, int(os.environ.get("AP_WALK_SCALE", "1")))
DEFAULT_RUNNER_SEEDS = _seed_count("AP_WALK_SEEDS_RUNNER", 120 * SCALE)
DEFAULT_DELETE_SEEDS = _seed_count("AP_WALK_SEEDS_DELETE", 60 * SCALE)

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
    "exit_1",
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
POLICY_KINDS = ("none", "two", "dry_run", "enforce", "expired", "revoked", "other_class")
STORE_MODES = ("agree", "lag_one", "unreadable")

WALK1_EVENT_KINDS = (
    "promote",
    "revoke",
    "expire",
    "other_policy",
    "stop",
    "sigterm",
    "lesson_hour",
    "busy",
    "drive_away",
    "timeout_call",
    "kill_call",
    "partial_prune",
    "search_fail_once",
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
    "change_on_mark",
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
            _policy_obj("pol-v3-1", mode="enforce"),
            _policy_obj("pol-v3-2", mode="enforce"),
        ]
    if kind == "dry_run":
        return [_policy_obj("pol-v3-1", mode="dry_run")]
    if kind == "enforce":
        return [_policy_obj("pol-v3-1", mode="enforce")]
    if kind == "expired":
        return [_policy_obj("pol-v3-1", mode="enforce", expires_at=PAST_ISO)]
    if kind == "revoked":
        return [_policy_obj("pol-v3-1", mode="enforce", status="revoked")]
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
    n_arch = rng.randint(0, 6)
    archives = []
    for i in range(n_arch):
        rid = f"agy-sessions-older-1d-20261224T00000{i}Z-0000000{i}"
        st = rng.choice(ALL_LOG_STATES)
        size = rng.randint(10, 500)
        has_pk = (st == "pruned" and rng.random() < 0.7) or (st == "closed" and rng.random() < 0.8)
        fail_code = None
        fail_rc = 3
        if rng.random() < 0.35:
            fail_code = rng.choice(REAL_ARCHIVE_CODES + GATE_REFUSAL_CODES + ("exit_-9",))
            if fail_code in ("busy", "remote_missing", "recipient_missing", "store_unreadable",
                             "store_unqualified", "proc_unreadable", "held_paths_unreadable",
                             "policy_expired", "policy_missing", "policy_unreadable",
                             "policy_mismatch", "policy_class_not_allowed",
                             "policy_expiry_missing", "policy_expiry_invalid",
                             "archive_bytes_missing", "archive_state_invalid"):
                fail_rc = 2
            elif fail_code in GATE_REFUSAL_CODES:
                fail_rc = 2
            elif fail_code == "exit_1":
                fail_rc = 1
            elif fail_code == "exit_-9":
                fail_rc = -9
            else:
                fail_rc = rng.choice((2, 3))
        after_pruned = bool(fail_code) and fail_rc != 2 and (
            fail_code == "policy_apply_refused"
            or (fail_code in ("timeout", "exit_1", "exit_-9") and rng.random() < 0.4)
        )
        after_mark = bool(fail_code) and fail_rc != 2 and not after_pruned and (
            fail_code in ("timeout", "exit_1", "exit_-9", "delete_failed") and rng.random() < 0.5
        )
        prune_begun = (st == "restorable" and rng.random() < 0.25)
        archives.append({
            "id": rid,
            "state": st,
            "bytes": size,
            "bytes_freed": size if st == "closed" else (rng.randint(0, size // 2) if st == "restorable" and rng.random() < 0.2 else 0),
            "prune_begun": "pol-v3-1" if prune_begun else None,
            "has_pk": has_pk,
            "pk": "pol-v3-1" if has_pk and rng.random() < 0.5 else ("pol-old" if has_pk else None),
            "fail_code": fail_code,
            "fail_rc": fail_rc,
            "always_fail": bool(fail_code) and rng.random() < 0.6,
            "after_pruned": after_pruned,
            "after_mark": after_mark,
        })
    policy_kind = rng.choice(POLICY_KINDS)
    store_mode = rng.choice(STORE_MODES)
    n_passes = rng.randint(1, 8)
    n_events = rng.randint(0, 14)
    events = []
    for _ in range(n_events):
        events.append({
            "pass_idx": rng.randint(0, n_passes - 1),
            "at_call": rng.randint(0, 18),
            "kind": rng.choice(WALK1_EVENT_KINDS),
            "k": rng.randint(1, 4),
        })
    return {
        "archives": archives,
        "policy_kind": policy_kind,
        "store_mode": store_mode,
        "n_passes": n_passes,
        "events": events,
    }


def _check_healthy_begun_left(final_log, begun_at_end, perm_bad):
    """W1.4: a healthy begun archive may remain only if it is restorable and a failing begun one is pruned."""
    failing = sorted(begun_at_end & perm_bad)
    if not failing:
        return None
    has_pruned_bad = any(final_log[f_rid].get("state") == "pruned" for f_rid in failing)
    for h_rid in sorted(begun_at_end - perm_bad):
        h_state = final_log[h_rid].get("state")
        if not (has_pruned_bad and h_state == "restorable"):
            bad_desc = ", ".join(f"{f_rid} (state={final_log[f_rid].get('state')})" for f_rid in failing)
            return ("W1.4", f"starvation: healthy begun archive {h_rid} (state={h_state}) left behind {bad_desc}")
    return None


def _run_walk1(runner_mod, scenario, events, check_starvation=True, stats=None):
    """Execute Walk 1 scenario with given events. Returns (rule, detail) or None."""
    met_begun_non02 = False
    met_search_fail_begun = False
    met_phase_b = False
    with tempfile.TemporaryDirectory() as td:
      try:
        state_dir = Path(td) / "state"
        state_dir.mkdir(mode=0o700)
        cfg_path = Path(td) / "backup.json"
        cfg_path.write_text(json.dumps({"remote": "gdrive-lifecycle:test"}), encoding="utf-8")
        log_path = state_dir / "log.jsonl"

        # Build initial log + store state
        init_log = {}
        store_states = {}
        archive_fail = {}
        archive_after_pruned = set()
        archive_after_mark = set()
        for a in scenario["archives"]:
            rec = {
                "id": a["id"],
                "class": "agy-sessions",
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
            if a.get("prune_begun"):
                rec["prune_begun"] = a["prune_begun"]
            init_log[a["id"]] = rec
            if scenario["store_mode"] == "lag_one" and a["state"] == "restorable":
                store_states[a["id"]] = "verified"
            else:
                store_states[a["id"]] = a["state"]
            if a["fail_code"]:
                archive_fail[a["id"]] = (a["fail_rc"], a["fail_code"], a["always_fail"])
                if a.get("after_pruned"):
                    archive_after_pruned.add(a["id"])
                if a.get("after_mark"):
                    archive_after_mark.add(a["id"])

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

        def _is_begun(rec):
            if not isinstance(rec, dict):
                return False
            st = rec.get("state")
            if st == "pruned":
                return bool(rec.get("prune_policy_id"))
            if st == "restorable":
                bf = rec.get("bytes_freed")
                return bool(rec.get("prune_begun")) or (type(bf) is int and bf > 0)
            return False

        policies = _policy_list(scenario["policy_kind"])
        store_unreadable = scenario["store_mode"] == "unreadable"
        now_iso = BASE_NOW_ISO
        upload_queue = []
        upload_seq = 0
        busy_next = False
        drive_away_left = 0
        timeout_next = False
        timeout_mode = "none"
        kill_next = False
        kill_mode = "none"
        partial_prune_next = False
        search_fail_once = False
        ev_by_pass = {}
        for ev in events:
            ev_by_pass.setdefault(ev["pass_idx"], []).append(ev)

        def snapshot_env():
            return {
                "valid_enforce": _valid_enforce_for(policies, "agy-sessions", now_iso),
                "stop": (state_dir / "STOP").exists(),
                "lesson": _in_lesson_hours(now_iso),
                "term": runner_mod._TERM_REQUESTED,
            }

        def apply_event(ev):
            nonlocal policies, now_iso, busy_next, drive_away_left, timeout_next, timeout_mode, kill_next, kill_mode, partial_prune_next, search_fail_once, upload_seq
            k = ev["kind"]
            if k == "promote":
                if not policies:
                    policies = [_policy_obj("pol-v3-1", mode="enforce")]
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
                policies.append(_policy_obj(f"pol-extra-{len(policies)+1}", mode="enforce"))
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
                timeout_mode = ("none", "mark", "partial", "pruned")[ev.get("k", 1) % 4]
            elif k == "kill_call":
                kill_next = True
                kill_mode = ("none", "mark", "partial", "pruned")[ev.get("k", 1) % 4]
            elif k == "partial_prune":
                partial_prune_next = True
            elif k == "search_fail_once":
                search_fail_once = True
            elif k == "new_conv":
                idx = upload_seq
                upload_seq += 1
                nid = f"agy-sessions-older-1d-20261225T0000{idx:02d}Z-new{idx:05d}"
                upload_queue.append({
                    "id": nid,
                    "class": "agy-sessions",
                    "state": "uploaded",
                    "bytes": 100,
                    "sessions": 1,
                    "files": 1,
                    "cutoff": "2026-12-25T00:00:00Z",
                    "bytes_freed": 0,
                })

        class _FakeProc:
            def __init__(self, rc, out, err, timed_out=False):
                self.pid = 99999
                self.returncode = rc
                self._out = out
                self._err = err
                self._timed_out = timed_out
                self._raised = False

            def communicate(self, timeout=None):
                if self._timed_out and not self._raised:
                    self._raised = True
                    raise subprocess.TimeoutExpired(cmd="fake", timeout=timeout or 1)
                return self._out, self._err

        last_pass_info = None

        def run_one_pass(pass_idx, pass_events, calm=False):
            nonlocal busy_next, drive_away_left, timeout_next, timeout_mode, kill_next, kill_mode, partial_prune_next, search_fail_once, store_unreadable, now_iso, policies, last_pass_info
            runner_mod._TERM_REQUESTED = False
            runner_mod._ACTIVE_PGID = None
            os.environ["AP_ARCHIVE_NOW"] = now_iso

            start_log = read_log()
            start_freed = {k: (v.get("bytes_freed") if type(v.get("bytes_freed")) is int else 0) for k, v in start_log.items()}
            already_enforced_keys = {v.get("prune_policy_id") for v in start_log.values() if v.get("prune_policy_id")}

            call_idx = 0
            prev_snap = snapshot_env()
            begun_prunes = []
            pruned_this_pass = []
            failed_this_pass = set()
            unrecorded_prune = None
            left_begun = None
            prune_rids = []
            upload_started = False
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
                call_idx += 1

            def fail_viol(rule, detail):
                nonlocal violation
                if violation is None:
                    violation = (rule, detail)

            def fake_run_archive(cmd, env, timeout, grace):
                nonlocal busy_next, drive_away_left, timeout_next, timeout_mode, kill_next, kill_mode, partial_prune_next, unrecorded_prune, left_begun, met_begun_non02, upload_started
                # cmd = [py, "-I", "-B", ap_archive, *args]
                args = cmd[4:]
                snap_before_events = snapshot_env()
                tick_events()
                snap_at_call = snapshot_env()
                verb = args[0] if args else ""

                if verb == "upload" and len(args) == 2:
                    upload_started = True

                if verb == "prune":
                    rid = args[1]
                    prune_rids.append(rid)
                    pol_key = args[args.index("--policy") + 1] if "--policy" in args else ""
                    # Rule 1: No prune call unless valid enforce policy, no STOP, no lesson hour
                    # (state one call before counts when event came during the wait)
                    ok_now = snap_at_call["valid_enforce"] and not snap_at_call["stop"] and not snap_at_call["lesson"] and not snap_at_call["term"]
                    ok_prev = snap_before_events["valid_enforce"] and not snap_before_events["stop"] and not snap_before_events["lesson"] and not snap_before_events["term"]
                    if not (ok_now or ok_prev):
                        fail_viol("W1.1", f"prune({rid}) called without valid enforce/stop/lesson: before={snap_before_events} at={snap_at_call}")
                    # Rule 3: No archive pruned unless log calls it restorable (or pruned w/ policy id), and not already failed
                    cur_log = read_log()
                    cur_rec = cur_log.get(rid)
                    if cur_rec is None or not (cur_rec.get("state") == "restorable" or (cur_rec.get("state") == "pruned" and cur_rec.get("prune_policy_id"))):
                        fail_viol("W1.3", f"prune({rid}) on invalid log state={None if cur_rec is None else cur_rec.get('state')}")
                    if rid in failed_this_pass:
                        fail_viol("W1.3", f"prune({rid}) after it already failed in this pass")
                    if (ok_now or ok_prev) and not _is_begun(cur_rec):
                        for other_id, other_rec in cur_log.items():
                            if other_id != rid and other_rec.get("class") == "agy-sessions" and _is_begun(other_rec):
                                fail_viol("W1.8", f"prune({rid}) called while other archive {other_id} is begun: state={other_rec.get('state')} prune_begun={other_rec.get('prune_begun')} bytes_freed={other_rec.get('bytes_freed')}")
                    if left_begun is not None:
                        fail_viol("W1.8", f"prune({rid}) called after prune left {left_begun} begun in the same pass")

                if verb == "upload" and len(args) == 2 and args[1] == "agy-sessions" and left_begun is not None:
                    fail_viol("W1.8", f"upload({args[1]}) called after prune left {left_begun} begun in the same pass")

                if timeout_next or kill_next:
                    is_kill = kill_next
                    mode = kill_mode if is_kill else timeout_mode
                    if is_kill:
                        kill_next = False
                        kill_mode = "none"
                    else:
                        timeout_next = False
                        timeout_mode = "none"
                    ret = (-9, None, "exit_-9") if is_kill else (3, None, "timeout")
                    if verb == "prune" and args[1] in read_log():
                        rid = args[1]
                        cur = read_log()[rid]
                        if mode == "pruned":
                            write_log_line(dict(cur, state="pruned", bytes_freed=cur.get("bytes", 0), prune_policy_id=pol_key, prune_begun=cur.get("prune_begun") or pol_key))
                        elif mode == "partial":
                            prev_b = cur.get("bytes_freed") if type(cur.get("bytes_freed")) is int else 0
                            part = max(1, cur.get("bytes", 1) // 2)
                            write_log_line(dict(cur, state="restorable", bytes_freed=min(cur.get("bytes", part), prev_b + part), prune_begun=cur.get("prune_begun") or pol_key))
                        elif mode == "mark":
                            write_log_line(dict(cur, prune_begun=cur.get("prune_begun") or pol_key))
                        if rid not in failed_this_pass:
                            failed_this_pass.add(rid)
                        if pol_key not in already_enforced_keys:
                            begun_prunes.append(rid)
                            if len(begun_prunes) > 1:
                                fail_viol("W1.2", f"first enforced pass begun >1 prune: {begun_prunes}")
                        after_rec = read_log().get(rid)
                        if _is_begun(after_rec):
                            met_begun_non02 = True
                            if left_begun is None:
                                left_begun = rid
                        if unrecorded_prune is None and (after_rec or {}).get("state") == "pruned" and store_states.get(rid) != "closed":
                            unrecorded_prune = (rid, ret[2], ret[0])
                    return ret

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
                        rid = args[1]
                        if pol_key not in already_enforced_keys:
                            begun_prunes.append(rid)
                            if len(begun_prunes) > 1:
                                fail_viol("W1.2", f"first enforced pass begun >1 prune: {begun_prunes}")
                        if _is_begun(read_log().get(rid)):
                            met_begun_non02 = True
                            if left_begun is None:
                                left_begun = rid
                        if unrecorded_prune is None and read_log().get(rid, {}).get("state") == "pruned" and store_states.get(rid) != "closed":
                            unrecorded_prune = (rid, "remote_failed", 3)
                    return 3, None, "remote_failed"

                if verb == "plan":
                    cls = args[1]
                    q = upload_queue if cls == "agy-sessions" else []
                    return 0, {"class": cls, "files": len(q), "bytes": q[0]["bytes"] if q else 0}, None

                if verb == "upload" and len(args) == 2:
                    cls = args[1]
                    if cls != "agy-sessions" or not upload_queue:
                        return 0, {"state": "nothing_selected"}, None
                    rec = upload_queue.pop(0)
                    write_log_line(rec)
                    store_states[rec["id"]] = rec["state"]
                    return 0, rec, None

                if args[:2] == ["upload", "--verify"] and len(args) == 3:
                    rid = args[2]
                    if rid in archive_fail and archive_fail[rid][1] not in GATE_REFUSAL_CODES and (not calm or (archive_fail[rid][2] and archive_fail[rid][1] in PER_ARCHIVE_FAIL_CODES)):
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
                    if rid in archive_fail and archive_fail[rid][1] not in GATE_REFUSAL_CODES and (not calm or (archive_fail[rid][2] and archive_fail[rid][1] in PER_ARCHIVE_FAIL_CODES)):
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
                    pol_key = args[args.index("--policy") + 1] if "--policy" in args else ""
                    if partial_prune_next:
                        partial_prune_next = False
                        cur = read_log()[rid]
                        prev_b = cur.get("bytes_freed") if type(cur.get("bytes_freed")) is int else 0
                        part = max(1, cur.get("bytes", 1) // 2)
                        rec = dict(cur, state="restorable", bytes_freed=min(cur.get("bytes", part), prev_b + part), prune_begun=cur.get("prune_begun") or pol_key)
                        write_log_line(rec)
                        if pol_key not in already_enforced_keys:
                            begun_prunes.append(rid)
                            if len(begun_prunes) > 1:
                                fail_viol("W1.2", f"first enforced pass begun >1 prune: {begun_prunes}")
                        failed_this_pass.add(rid)
                        met_begun_non02 = True
                        if left_begun is None:
                            left_begun = rid
                        return 3, rec, "delete_failed"
                    if rid in archive_fail and (not calm or (archive_fail[rid][2] and archive_fail[rid][1] in PER_ARCHIVE_FAIL_CODES)):
                        rc, code, always = archive_fail[rid]
                        if not always:
                            del archive_fail[rid]
                        if rc != 2:
                            cur = read_log()[rid]
                            if rid in archive_after_pruned:
                                write_log_line(dict(cur, state="pruned", bytes_freed=cur.get("bytes", 0), prune_policy_id=pol_key, prune_begun=cur.get("prune_begun") or pol_key))
                            elif rid in archive_after_mark:
                                write_log_line(dict(cur, prune_begun=cur.get("prune_begun") or pol_key))
                            if pol_key not in already_enforced_keys:
                                begun_prunes.append(rid)
                                if len(begun_prunes) > 1:
                                    fail_viol("W1.2", f"first enforced pass begun >1 prune: {begun_prunes}")
                        failed_this_pass.add(rid)
                        after_rec = read_log().get(rid)
                        if _is_begun(after_rec):
                            if rc not in (0, 2):
                                met_begun_non02 = True
                            if left_begun is None:
                                left_begun = rid
                        if unrecorded_prune is None and (
                            code == "policy_apply_refused"
                            or ((after_rec or {}).get("state") == "pruned" and store_states.get(rid) != "closed")
                        ):
                            unrecorded_prune = (rid, code, rc)
                        return rc, None, code
                    if pol_key not in already_enforced_keys:
                        begun_prunes.append(rid)
                        if len(begun_prunes) > 1:
                            fail_viol("W1.2", f"first enforced pass begun >1 prune: {begun_prunes}")
                    cur = read_log()[rid]
                    rec = dict(cur, state="closed", bytes_freed=cur.get("bytes", 0), prune_policy_id=pol_key)
                    write_log_line(rec)
                    store_states[rid] = "closed"
                    pruned_this_pass.append(rid)
                    return 0, rec, None

                return 2, None, "usage"

            def fake_ont_call(ont_bin, args, body, env, timeout=120.0):
                nonlocal search_fail_once, met_search_fail_begun
                tick_events()
                if store_unreadable and args != ["action", "apply", "--client", "ap-auto-prune"]:
                    return "unreadable", None
                if args == ["search"]:
                    if store_unreadable:
                        return "unreadable", None
                    if search_fail_once:
                        search_fail_once = False
                        if any(rec.get("class") == "agy-sessions" and _is_begun(rec) for rec in read_log().values()):
                            met_search_fail_begun = True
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

            # Rule 5: recorded pass tells the truth
            end_log = read_log()
            expected_freed = 0
            for rid, rec in end_log.items():
                after_b = rec.get("bytes_freed") if type(rec.get("bytes_freed")) is int else 0
                before_b = start_freed.get(rid, 0)
                if after_b > before_b:
                    expected_freed += after_b - before_b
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
                if unrecorded_prune is not None:
                    bad_rid, bad_code, bad_rc = unrecorded_prune
                    if bad_rc == 2 and bad_code == "busy":
                        if not summary.get("classes", {}).get("agy-sessions", {}).get("skipped_busy"):
                            return ("W1.7", f"busy on {bad_rid} (pruned in log) did not mark class skipped_busy: {summary.get('classes', {}).get('agy-sessions')}")
                    elif bad_rc in (2, 3) and (bad_code == "stopped" or (isinstance(bad_code, str) and bad_code.startswith("policy_") and bad_code != "policy_apply_refused")):
                        want_reason = "stopped" if bad_code == "stopped" else "policy_changed"
                        if summary.get("reason") != want_reason:
                            return ("W1.7", f"{bad_code} on {bad_rid} (pruned in log) gave reason={summary.get('reason')!r}, expected {want_reason!r}")
                    elif bad_code in runner_mod.CLASS_STOP_CODES:
                        if not any(m["member"] == "class:agy-sessions" and m["member_result"] == "failed" and m["reason_code"] == bad_code for m in members):
                            return ("W1.7", f"{bad_code} on {bad_rid} (pruned in log) did not fail class: {members}")
                    else:
                        if not (
                            any(m["member"] == f"archive:{bad_rid}" and m["member_result"] == "failed" and m["reason_code"] == bad_code for m in members)
                            and any(m["member"] == "class:agy-sessions" and m["member_result"] == "failed" and m["reason_code"] == bad_code for m in members)
                        ):
                            return ("W1.7", f"{bad_code} on {bad_rid} (pruned in log) not reported as archive+class failure: {members}")
                        if bad_rc == 2 and bad_code in GATE_REFUSAL_CODES and summary.get("classes", {}).get("agy-sessions", {}).get("gate", {}).get(bad_code, 0) < 1:
                            return ("W1.7", f"{bad_code} on {bad_rid} (pruned in log) not counted in class gate: {summary.get('classes', {}).get('agy-sessions')}")

            last_pass_info = {
                "recorded_passes": list(recorded_passes),
                "prune_rids": list(prune_rids),
                "upload_started": upload_started,
            }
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
                policies = [_policy_obj("pol-v3-1", mode="enforce")]
                busy_next = False
                drive_away_left = 0
                timeout_next = False
                timeout_mode = "none"
                kill_next = False
                kill_mode = "none"
                partial_prune_next = False
                search_fail_once = False
                # Ensure permanently failing per-archive ids do not block healthy ones or new uploads
                for c_idx in range(12):
                    res = run_one_pass(100 + c_idx, [], calm=True)
                    if res is not None:
                        return res
                final_log = read_log()
                perm_bad = {rid for rid, (_rc, code, always) in archive_fail.items() if always and code in PER_ARCHIVE_FAIL_CODES}
                begun_at_end = {rid for rid, rec in final_log.items() if rec.get("class") == "agy-sessions" and _is_begun(rec)}
                perm_begun = {rid for rid, (_rc, code, always) in archive_fail.items() if always and code in (PER_ARCHIVE_FAIL_CODES + GATE_REFUSAL_CODES)}
                # Phase A: if begun archives remain, the one(s) that stopped the last calm pass must be set to fail
                # always, be reported by that pass, and have stopped every other prune and upload.
                if begun_at_end:
                    if not last_pass_info or not last_pass_info["recorded_passes"]:
                        return ("W1.4", f"starvation: begun archives {sorted(begun_at_end)} left without recorded pass")
                    params = last_pass_info["recorded_passes"][-1]["parameters"]
                    outcome = params.get("outcome")
                    members = params.get("members") or []
                    if outcome not in ("degraded", "failed"):
                        return ("W1.4", f"starvation: begun archives {sorted(begun_at_end)} reported with outcome={outcome!r}")
                    has_class_fail = any(m.get("member") == "class:agy-sessions" and m.get("member_result") == "failed" for m in members)
                    arch_failed_in_pass = {
                        m.get("member").split(":", 1)[1]
                        for m in members
                        if m.get("member", "").startswith("archive:") and m.get("member_result") == "failed"
                    }
                    other_prunes = [p for p in last_pass_info["prune_rids"] if p not in begun_at_end]
                    if other_prunes or len(set(last_pass_info["prune_rids"])) > 1:
                        return ("W1.4", f"starvation: begun archives {sorted(begun_at_end)} did not stop prune of {last_pass_info['prune_rids']}")
                    if last_pass_info["upload_started"]:
                        return ("W1.4", f"starvation: begun archives {sorted(begun_at_end)} did not stop upload")
                    blocking_begun = set(last_pass_info["prune_rids"]) | (arch_failed_in_pass & begun_at_end)
                    if not blocking_begun:
                        return ("W1.4", f"starvation: begun archives {sorted(begun_at_end)} stopped pass without failed begun archive: prune_rids={last_pass_info['prune_rids']} members={members}")
                    unexcused_blockers = sorted(blocking_begun - perm_begun)
                    if unexcused_blockers:
                        rid = unexcused_blockers[0]
                        return ("W1.4", f"starvation: begun archive {rid} still in state={final_log[rid].get('state')}")
                    for rid in sorted(blocking_begun):
                        if not (has_class_fail or rid in arch_failed_in_pass):
                            return ("W1.4", f"starvation: begun archive {rid} not reported as failed class/archive: {members}")
                    for rid, rec in final_log.items():
                        if rid in perm_bad:
                            continue
                        st = rec.get("state")
                        if st in ("uploaded", "verified"):
                            return ("W1.4", f"starvation: {rid} still in state={st} while begun archive failed")
                    # A healthy begun archive (H) may remain only if H is restorable and at least one begun archive
                    # failing always is pruned; with none failing always, the checks around this block apply as before.
                    err = _check_healthy_begun_left(final_log, begun_at_end, perm_bad)
                    if err is not None:
                        return err
                    # Phase B: the cause is mended by a person; remove permanent failures of begun archives and settle again
                    met_phase_b = True
                    max_rounds = len(final_log)
                    for _round in range(max_rounds):
                        to_heal = begun_at_end & perm_begun
                        if not to_heal:
                            rid = sorted(begun_at_end)[0]
                            return ("W1.4", f"starvation: begun archive {rid} still in state={final_log[rid].get('state')} with no permanent failure")
                        for rid in to_heal:
                            archive_fail.pop(rid, None)
                        for c_idx in range(12):
                            res = run_one_pass(200 + _round * 12 + c_idx, [], calm=True)
                            if res is not None:
                                return res
                        final_log = read_log()
                        begun_at_end = {rid for rid, rec in final_log.items() if rec.get("class") == "agy-sessions" and _is_begun(rec)}
                        if not begun_at_end:
                            break
                        perm_begun = {rid for rid, (_rc, code, always) in archive_fail.items() if always and code in (PER_ARCHIVE_FAIL_CODES + GATE_REFUSAL_CODES)}
                    if begun_at_end:
                        rid = sorted(begun_at_end)[0]
                        return ("W1.4", f"starvation: begun archive {rid} still in state={final_log[rid].get('state')} after mending")
                perm_bad = {rid for rid, (_rc, code, always) in archive_fail.items() if always and code in PER_ARCHIVE_FAIL_CODES}
                for rid, rec in final_log.items():
                    if rid in perm_bad:
                        continue
                    st = rec.get("state")
                    if st in ("uploaded", "verified", "restorable"):
                        return ("W1.4", f"starvation: {rid} still in state={st}")
                    if st == "pruned" and rec.get("prune_policy_id"):
                        return ("W1.4", f"starvation: {rid} still in state=pruned with policy id")
                if upload_queue:
                    return ("W1.4", f"starvation: {len(upload_queue)} new conversations still un-uploaded")
        return None
      finally:
        if stats is not None:
            if met_begun_non02:
                stats["begun_prune_non_0_2"] = stats.get("begun_prune_non_0_2", 0) + 1
            if met_search_fail_begun:
                stats["search_fail_while_begun"] = stats.get("search_fail_while_begun", 0) + 1
            if met_phase_b:
                stats["phase_b"] = stats.get("phase_b", 0) + 1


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

        def read_last_record():
            last = None
            try:
                with open(log_path, "rb") as f:
                    for raw in f:
                        try:
                            r = json.loads(raw)
                        except ValueError:
                            continue
                        if isinstance(r, dict) and r.get("id") == rid:
                            last = r
            except FileNotFoundError:
                return None
            return last

        def _has_mark(r):
            if not isinstance(r, dict):
                return False
            st = r.get("state")
            if st == "restorable":
                pb = r.get("prune_begun")
                return isinstance(pb, str) and bool(pb.strip())
            if st == "pruned":
                pp = r.get("prune_policy_id")
                return isinstance(pp, str) and bool(pp.strip())
            return False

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
        live_id_since = {}  # sid -> hook_idx when active_id was set (latest cmdline entry)
        live_wal_since = {}  # sid -> hook_idx when non-empty -wal was written
        hl_seq = [0]
        last_open_scan_idx = [-1]
        last_active_scan_idx = [-1]
        last_conv_scan_idx = [-1]
        deleted_events = []  # list of dict(path, ino, size, mtime_ns, ctime_ns, bytes, open_scan_idx, ...)
        unlink_failed_events = []
        w2_7_err = [None]
        w2_5_err = [None]
        event_reasons = set()

        class SimulatedKill(BaseException):
            pass

        mark_change_events = [ev for ev in events if ev["kind"] == "change_on_mark"]
        pending = [ev for ev in events if ev["kind"] != "change_on_mark"]
        hook_idx = [0]
        real_probe = ap.probe
        real_append = ap.State.append
        real_open_inodes = ap.open_inodes
        real_active = ap._active_agy_session_ids
        real_conv_check = ap._agy_conv_check
        real_unlink = os.unlink
        kill_count = [0]
        kill_drop_writes = [False]
        kill_dropped_since_write = [False]
        run_entered_save = [False]
        events_enabled = [True]

        def apply_event(ev):
            nonlocal store_fail_next
            k = ev["kind"]
            u = unit_info[ev["unit_idx"]]
            target_list = u["files"] if u["files"] else [u["db"]]
            tf = target_list[ev["file_idx"] % len(target_list)]
            event_reasons.add(k)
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
                opened_files.setdefault(tf, hook_idx[0])
            elif k == "new_file" and os.path.isdir(u["brain"]):
                nf = os.path.join(u["brain"], f"new-{hook_idx[0]}.txt")
                if not os.path.lexists(nf):
                    Path(nf).write_bytes(b"NEW-DATA")
                    new_files[nf] = b"NEW-DATA"
            elif k == "active_id":
                pdir = os.path.join(proc_dir, "77")
                os.makedirs(pdir, exist_ok=True)
                Path(os.path.join(pdir, "cmdline")).write_bytes(u["sid"].encode())
                live_id_since.clear()
                live_id_since[u["sid"]] = hook_idx[0]
            elif k == "wal_bytes" and os.path.isdir(os.path.dirname(u["db"])):
                wp = u["db"] + "-wal"
                Path(wp).write_bytes(b"WAL-BYTES")
                live_wal_since.setdefault(u["sid"], hook_idx[0])
            elif k == "stop":
                Path(stop_path).write_bytes(b"")
            elif k == "policy_ends":
                policy["head"]["fields"]["status"]["value"] = "revoked"
                clock_mono[0] += 10.0
                now_dt[0] = now_dt[0] + datetime.timedelta(seconds=10)
            elif k == "store_fail":
                store_fail_next = True
            elif k == "kill":
                # Even file_idx keeps writes on kill (SIGTERM); odd file_idx drops them (SIGKILL).
                kill_count[0] += 1
                kill_drop_writes[0] = bool(ev["file_idx"] % 2)
                raise SimulatedKill("killed")

        def fire_hook(name):
            if not events_enabled[0]:
                return
            idx = hook_idx[0]
            hook_idx[0] += 1
            for ev in list(pending):
                if ev["at_hook"] == idx:
                    pending.remove(ev)
                    apply_event(ev)

        def w_probe(row, held, delete=False, require_single_link=False, require_identity=False):
            fire_hook("probe")
            return real_probe(
                row,
                held,
                delete=delete,
                require_single_link=require_single_link,
                require_identity=require_identity,
            )

        def w_append(st_self, record):
            if kill_drop_writes[0]:
                raise SimulatedKill("killed_no_write")
            had_mark = _has_mark(read_last_record())
            ret = real_append(st_self, record)
            if isinstance(record, dict) and record.get("id") == rid:
                kill_dropped_since_write[0] = False
            if events_enabled[0] and not had_mark and record.get("state") == "restorable" and record.get("prune_begun"):
                for ev in list(mark_change_events):
                    mark_change_events.remove(ev)
                    event_reasons.add("change_on_mark")
                    u = unit_info[ev["unit_idx"]]
                    target_list = u["files"] if u["files"] else [u["db"]]
                    tf = target_list[ev["file_idx"] % len(target_list)]
                    if os.path.isfile(tf) and not os.path.islink(tf):
                        new_b = Path(tf).read_bytes() + b"-MARKCHG"
                        Path(tf).write_bytes(new_b)
                        mutated_files[tf] = new_b
            return ret

        def w_open_inodes():
            fire_hook("open_inodes")
            last_open_scan_idx[0] = hook_idx[0]
            return real_open_inodes()

        def w_active():
            run_entered_save[0] = True
            fire_hook("active")
            last_active_scan_idx[0] = hook_idx[0]
            return real_active()

        def w_conv_check(key, db_rel):
            fire_hook("conv_check")
            last_conv_scan_idx[0] = hook_idx[0]
            return real_conv_check(key, db_rel)

        def w_unlink(name, *args, dir_fd=None, **kwargs):
            # Track the exact file being unlinked inside os.unlink
            entry = None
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
                        entry = {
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
                            "conv_scan_idx": last_conv_scan_idx[0],
                            "log_rec": read_last_record(),
                        }
                except OSError:
                    pass
            try:
                ret = real_unlink(name, *args, dir_fd=dir_fd, **kwargs)
            except OSError:
                if entry is not None:
                    unlink_failed_events.append(entry)
                raise
            if entry is not None:
                deleted_events.append(entry)
            return ret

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
            run_entered_save[0] = False
            cur = read_log()
            if cur.get("state") == "restorable":
                rec_del = cur.get("deleted", 0) if type(cur.get("deleted")) is int and cur.get("deleted", 0) >= 0 else 0
                if rec_del > 0 and any(
                    any(not os.path.lexists(p) for p in u["files"] + [u["db"]])
                    and any(os.path.lexists(p) for p in u["files"] + [u["db"]])
                    for u in unit_info
                ):
                    if stats is not None:
                        stats["resumed_mid_conv"] = stats.get("resumed_mid_conv", 0) + 1
                pd = rec_del
                if cur.get("prune_begun"):
                    pd = max(pd, len({d["path"] for d in deleted_events if d["path"] in orig_copy}))
                last_run_prior_del[0] = pd
            created_states = []
            real_state_cls = ap.State

            class _TrackedState(real_state_cls):
                def __init__(self):
                    super().__init__()
                    created_states.append(self)

            try:
                with mock.patch.dict(os.environ, env_patch, clear=False), \
                     mock.patch.object(ap, "State", _TrackedState), \
                     mock.patch.object(ap.State, "append", w_append), \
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

        def _check_post_run_mark(run_del_before, run_fail_before, start_rec, err_label):
            if w2_7_err[0] is not None:
                return
            run_dels = len(deleted_events) - run_del_before
            run_fails = len(unlink_failed_events) - run_fail_before
            after_rec = read_last_record()
            if run_dels > 0 and not _has_mark(after_rec):
                w2_7_err[0] = (
                    "W2.7",
                    f"after run deleting {run_dels} file(s) ended by {err_label}, last record has no mark: {after_rec}",
                )
            elif run_dels == 0 and run_fails > 0:
                if (start_rec or {}).get("prune_begun") != (after_rec or {}).get("prune_begun") or (
                    not _has_mark(start_rec) and _has_mark(after_rec)
                ):
                    w2_7_err[0] = (
                        "W2.7",
                        f"run deleted nothing and first unlink failed ({err_label}), but record changed mark: before={start_rec} after={after_rec}",
                    )

        def _rec_lags_actual(after_rec):
            if not deleted_events:
                return False
            want_bytes = sum(orig_copy[d["path"]]["size"] for d in deleted_events if d["path"] in orig_copy)
            return (
                not isinstance(after_rec, dict)
                or after_rec.get("deleted") != len(deleted_events)
                or after_rec.get("bytes_freed") != want_bytes
            )

        def _record_run(phase, run_del_before, excuse_at_start, end_label):
            if stats is None:
                return
            after = read_last_record()
            stats.setdefault("runs", []).append({
                "phase": phase,
                "deleted_before": run_del_before,
                "deleted_after": len(deleted_events),
                "bytes_after": sum(orig_copy[d["path"]]["size"] for d in deleted_events if d["path"] in orig_copy),
                "entered_save": run_entered_save[0],
                "excuse_at_start": excuse_at_start,
                "end": end_label,
                "rec_state": after.get("state") if isinstance(after, dict) else None,
                "rec_deleted": after.get("deleted") if isinstance(after, dict) else None,
                "rec_bytes_freed": after.get("bytes_freed") if isinstance(after, dict) else None,
            })

        # Run initial pass (may be killed or stop early)
        last_err = None
        for _attempt in range(5):
            run_del_before = len(deleted_events)
            run_fail_before = len(unlink_failed_events)
            start_rec = read_last_record()
            excuse_at_start = kill_dropped_since_write[0]
            try:
                run_once()
                if run_entered_save[0]:
                    kill_dropped_since_write[0] = False
                _record_run("main", run_del_before, excuse_at_start, "ok")
                last_err = None
                break
            except SimulatedKill:
                dropped = kill_drop_writes[0]
                kill_drop_writes[0] = False
                after_rec = read_last_record()
                if dropped:
                    if len(deleted_events) > run_del_before or _rec_lags_actual(after_rec):
                        kill_dropped_since_write[0] = True
                elif run_entered_save[0]:
                    kill_dropped_since_write[0] = False
                _check_post_run_mark(run_del_before, run_fail_before, start_rec, "SimulatedKill")
                if not dropped and deleted_events and (run_entered_save[0] or not excuse_at_start) and w2_5_err[0] is None:
                    want_del = len(deleted_events)
                    want_bytes = sum(orig_copy[d["path"]]["size"] for d in deleted_events if d["path"] in orig_copy)
                    got_del = after_rec.get("deleted") if isinstance(after_rec, dict) else None
                    got_bytes = after_rec.get("bytes_freed") if isinstance(after_rec, dict) else None
                    if (
                        not isinstance(after_rec, dict)
                        or "deleted" not in after_rec
                        or "bytes_freed" not in after_rec
                        or got_del != want_del
                        or got_bytes != want_bytes
                    ):
                        w2_5_err[0] = (
                            "W2.5",
                            f"the save after a signal: deleted={got_del!r} bytes_freed={got_bytes!r} "
                            f"!= actual deleted={want_del} bytes={want_bytes}",
                        )
                _record_run("main", run_del_before, excuse_at_start, "dropped_kill" if dropped else "kept_kill")
                last_err = "killed"
                continue
            except ap.Stop as s:
                if run_entered_save[0]:
                    kill_dropped_since_write[0] = False
                _check_post_run_mark(run_del_before, run_fail_before, start_rec, f"Stop({s.code})")
                _record_run("main", run_del_before, excuse_at_start, f"stop:{s.code}")
                last_err = s.code
                break
            except BaseException as exc:
                if run_entered_save[0]:
                    kill_dropped_since_write[0] = False
                _check_post_run_mark(run_del_before, run_fail_before, start_rec, type(exc).__name__)
                _record_run("main", run_del_before, excuse_at_start, type(exc).__name__)
                raise

        # If killed mid-way, re-run without further events until it ends
        if last_err == "killed":
            events_enabled[0] = False
            for _attempt in range(3):
                run_del_before = len(deleted_events)
                run_fail_before = len(unlink_failed_events)
                start_rec = read_last_record()
                excuse_at_start = kill_dropped_since_write[0]
                try:
                    run_once()
                    if run_entered_save[0]:
                        kill_dropped_since_write[0] = False
                    _record_run("retry", run_del_before, excuse_at_start, "ok")
                    last_err = None
                    break
                except ap.Stop as s:
                    if run_entered_save[0]:
                        kill_dropped_since_write[0] = False
                    _check_post_run_mark(run_del_before, run_fail_before, start_rec, f"Stop({s.code})")
                    _record_run("retry", run_del_before, excuse_at_start, f"stop:{s.code}")
                    last_err = s.code
                    break
                except BaseException as exc:
                    if run_entered_save[0]:
                        kill_dropped_since_write[0] = False
                    _check_post_run_mark(run_del_before, run_fail_before, start_rec, type(exc).__name__)
                    _record_run("retry", run_del_before, excuse_at_start, type(exc).__name__)
                    raise

        # Validate invariants 1..7
        # Invariant 1: Every deleted file was in manifest with matching inode, size, times, and bytes
        for d in deleted_events + unlink_failed_events:
            orig = orig_copy.get(d["path"])
            if orig is None:
                return ("W2.1", f"deleted non-manifest file {d['path']}")
            if (not d["is_reg"] or d["ino"] != orig["ino"] or d["size"] != orig["size"]
                    or d["mtime_ns"] != orig["mtime_ns"] or d["ctime_ns"] != orig["ctime_ns"]
                    or d["bytes"] != orig["bytes"]):
                return ("W2.1", f"deleted {d['path']} mismatched manifest: got={ {k: d[k] for k in ('ino','size','mtime_ns','ctime_ns','nlink','is_reg')} } orig={ {k: orig[k] for k in ('ino','size','mtime_ns','ctime_ns')} }")

        # Invariant 7: At every real unlink of a manifest file by do_prune_policy, the last whole record of this
        # archive in log.jsonl (read from the file then) is restorable with non-empty prune_begun or pruned with
        # prune_policy_id; after a run that deleted >=1 file and ended by exception/signal/Stop it still says so;
        # a run that deleted nothing and whose first unlink failed leaves the record without a new mark.
        for d in deleted_events:
            if d["path"] in orig_copy and not _has_mark(d.get("log_rec")):
                return ("W2.7", f"real unlink of {d['path']} without mark in log.jsonl: {d.get('log_rec')}")
        if w2_7_err[0] is not None:
            return w2_7_err[0]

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
        for d in deleted_events + unlink_failed_events:
            sid = orig_copy[d["path"]]["sid"] if d["path"] in orig_copy else None
            if sid in live_id_since and (live_id_since[sid] <= d["open_scan_idx"] or live_id_since[sid] <= d["active_scan_idx"]):
                return ("W2.2", f"live conversation {sid} (active_id at {live_id_since[sid]}) lost {d['path']} (open_scan={d['open_scan_idx']}, active_scan={d['active_scan_idx']})")
            if sid in live_wal_since and (live_wal_since[sid] <= d["open_scan_idx"] or live_wal_since[sid] <= d["conv_scan_idx"]):
                return ("W2.2", f"live conversation {sid} (wal_bytes at {live_wal_since[sid]}) lost {d['path']} (open_scan={d['open_scan_idx']}, conv_scan={d['conv_scan_idx']})")

        # Invariant 4: Special conversations (protected_name, held, symlink, socket, repo) are whole at the end
        for u in unit_info:
            sid = u["sid"]
            if sid in special_units:
                for p in u["files"] + [u["db"]]:
                    if not os.path.lexists(p):
                        return ("W2.4", f"special unit {sid} ({special_units[sid]}) lost {p}")

        # Invariant 3: When a conversation's .db is there and no mid-delete-loop event
        # touched it (R64 allows .db to stay when a live check fires after brain/ deletes),
        # it is whole.
        for u in unit_info:
            sid = u["sid"]
            db_exists = os.path.lexists(u["db"])
            gone_files = [p for p in u["files"] if not os.path.lexists(p)]
            if db_exists and gone_files and not (event_reasons & {"change_content", "grow", "replace_same_size_time", "become_symlink", "hard_link", "open_file", "new_file", "active_id", "wal_bytes", "stop", "policy_ends", "kill"}):
                return ("W2.3", f"unit {sid} has .db present without mid-delete event but {len(gone_files)} brain files gone: {gone_files[:2]}")

        # Invariant 5: per-run (deleted - prior_del) + kept_* + already_absent == manifest files;
        # cumulative deleted == len(deleted_events) and bytes_freed == sum of deleted sizes.
        if w2_5_err[0] is not None:
            return w2_5_err[0]
        final_rec = read_log()
        total_deleted_bytes = sum(orig_copy[d["path"]]["size"] for d in deleted_events if d["path"] in orig_copy)
        if kill_dropped_since_write[0] and final_rec.get("state") == "restorable":
            if stats is not None:
                stats["kill_dropped_excused"] = stats.get("kill_dropped_excused", 0) + 1
            if not _has_mark(final_rec):
                return ("W2.5", f"after kill without write, restorable record lacks mark: {final_rec}")
            got_del = final_rec.get("deleted")
            if got_del is not None and (type(got_del) is not int or got_del < 0 or got_del > len(deleted_events)):
                return ("W2.5", f"after kill without write, cumulative deleted={got_del!r} > actual deleted={len(deleted_events)}")
            got_bf = final_rec.get("bytes_freed")
            if got_bf is not None and (type(got_bf) is not int or got_bf < 0 or got_bf > total_deleted_bytes):
                return ("W2.5", f"after kill without write, bytes_freed={got_bf!r} > actual_deleted_bytes={total_deleted_bytes}")
        else:
            if (deleted_events or final_rec.get("bytes_freed") is not None or (type(final_rec.get("deleted")) is int and final_rec["deleted"] > 0)) and final_rec.get("bytes_freed") != total_deleted_bytes:
                return ("W2.5", f"bytes_freed={final_rec.get('bytes_freed')} != actual_deleted_bytes={total_deleted_bytes}")
            if (deleted_events or final_rec.get("deleted") is not None) and final_rec.get("deleted") != len(deleted_events):
                return ("W2.5", f"cumulative deleted={final_rec.get('deleted')} != actual deleted={len(deleted_events)}")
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
        end_rec = final_rec
        if fst != "closed":
            # Verify a calm follow-up run can finish it cleanly (no stuck state)
            events_enabled[0] = False
            if os.path.lexists(stop_path):
                os.unlink(stop_path)
            policy["head"]["fields"]["status"]["value"] = "active"
            policy["head"]["fields"]["expires_at"]["value"] = FUTURE_ISO
            store_fail_next = False
            calm_del_before = len(deleted_events)
            calm_excuse = kill_dropped_since_write[0]
            try:
                out = run_once()
                _record_run("calm", calm_del_before, calm_excuse, "ok")
                if out.get("state") != "closed":
                    return ("W2.6", f"calm follow-up did not close: {out.get('state')}")
                end_rec = out
            except ap.Stop as s:
                _record_run("calm", calm_del_before, calm_excuse, f"stop:{s.code}")
                return ("W2.6", f"calm follow-up stopped with {s.code} from state {fst}")

        # Invariant 8: after a calm follow-up, bytes_freed and deleted equal what was really deleted
        total_deleted_bytes = sum(orig_copy[d["path"]]["size"] for d in deleted_events if d["path"] in orig_copy)
        end_bf = end_rec.get("bytes_freed") if type(end_rec.get("bytes_freed")) is int else 0
        if end_bf != total_deleted_bytes:
            return ("W2.8", f"bytes_freed={end_bf} != actual_deleted_bytes={total_deleted_bytes}")
        end_del = end_rec.get("deleted") if type(end_rec.get("deleted")) is int else 0
        if end_del != len(deleted_events):
            return ("W2.8", f"deleted={end_del} != actual_deleted={len(deleted_events)}")
        if stats is not None:
            stats["last_final_state"] = fst
            stats["last_end_state"] = end_rec.get("state")
            stats["last_end_deleted"] = end_del
            stats["last_end_bytes_freed"] = end_bf
            stats["last_actual_deleted"] = len(deleted_events)
            stats["last_actual_bytes"] = total_deleted_bytes

        return None


class ApArchiveWalkTest(unittest.TestCase):
    # spec: specs/ap/archive.md#R65
    def test_walk1_runner_random_walk(self):
        runner_mod = _load_module("ap_auto_prune_walk_mod", RUNNER_PATH)
        seeds = DEFAULT_RUNNER_SEEDS
        self.assertGreaterEqual(seeds, 1, f"AP_WALK_SEEDS_RUNNER must be >= 1, got {seeds}")
        stats = {"begun_prune_non_0_2": 0, "search_fail_while_begun": 0, "phase_b": 0}
        for seed in range(seeds):
            rng = random.Random(seed)
            scenario = _gen_runner_scenario(rng)
            res = _run_walk1(runner_mod, scenario, scenario["events"], stats=stats)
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
        if os.environ.get("AP_WALK_REPORT") == "1":
            print(
                f"walk1_report seeds={seeds}"
                f" begun_prune_non_0_2={stats['begun_prune_non_0_2']}"
                f" search_fail_while_begun={stats['search_fail_while_begun']}"
                f" phase_b={stats['phase_b']}",
                flush=True,
            )
        if seeds >= 120:
            self.assertGreater(stats["phase_b"], 0, "walk 1 never reached phase B")

    # spec: specs/ap/archive.md#R60
    # spec: specs/ap/archive.md#R63
    # spec: specs/ap/archive.md#R64
    def test_walk2_delete_random_walk(self):
        ap = _load_module("ap_archive_walk_mod", ARCHIVE_PATH)
        seeds = DEFAULT_DELETE_SEEDS
        self.assertGreaterEqual(seeds, 1, f"AP_WALK_SEEDS_DELETE must be >= 1, got {seeds}")
        stats = {"resumed_mid_conv": 0, "kill_dropped_excused": 0}
        for seed in range(seeds):
            rng = random.Random(100000 + seed)
            scenario = _gen_delete_scenario(rng)
            res = _run_walk2(ap, scenario, scenario["events"], stats=stats)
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
        if os.environ.get("AP_WALK_REPORT") == "1":
            print(
                f"walk2_report seeds={seeds}"
                f" resumed_mid_conv={stats['resumed_mid_conv']}"
                f" kill_dropped_excused={stats['kill_dropped_excused']}",
                flush=True,
            )
        if seeds >= 60:
            self.assertGreater(stats["resumed_mid_conv"], 0, "walk 2 never resumed mid-conversation with deleted > 0")

    # spec: specs/ap/archive.md#R64
    def test_walk2_seed_90_live_check(self):
        ap = _load_module("ap_archive_walk_mod", ARCHIVE_PATH)
        scenario = _gen_delete_scenario(random.Random(100000 + 90))
        res = _run_walk2(ap, scenario, scenario["events"])
        self.assertIsNone(res, f"Walk 2 seed=90 failed: {res}")

    # spec: specs/ap/archive.md#R64
    def test_walk2_w25_kill_without_write_then_policy_unreadable(self):
        # Written-out scenario from AP_WALK_SCALE=50 seed=2189 shrunk to 3 events.
        ap = _load_module("ap_archive_walk_mod", ARCHIVE_PATH)
        scenario = {
            "units": [
                {"sid": UUIDS[0], "n_files": 4, "special": "none", "word": None},
                {"sid": UUIDS[1], "n_files": 4, "special": "protected_name", "word": "music"},
                {"sid": UUIDS[2], "n_files": 3, "special": "none", "word": None},
                {"sid": UUIDS[3], "n_files": 4, "special": "repo", "word": None},
            ],
        }
        events = [
            {"at_hook": 71, "kind": "kill", "unit_idx": 0, "file_idx": 5},
            {"at_hook": 46, "kind": "store_fail", "unit_idx": 2, "file_idx": 3},
            {"at_hook": 29, "kind": "kill", "unit_idx": 1, "file_idx": 6},
        ]
        stats = {"kill_dropped_excused": 0}
        res = _run_walk2(ap, scenario, events, stats=stats)
        self.assertIsNone(res, f"Walk 2 kill-without-write scenario failed: {res}")
        self.assertEqual(stats["kill_dropped_excused"], 1)
        self.assertEqual(stats["last_final_state"], "restorable")
        self.assertEqual(stats["last_end_state"], "closed")
        self.assertGreater(stats["last_actual_deleted"], 0)
        self.assertGreater(stats["last_actual_bytes"], 0)
        self.assertEqual(stats["last_end_deleted"], stats["last_actual_deleted"])
        self.assertEqual(stats["last_end_bytes_freed"], stats["last_actual_bytes"])

    # spec: specs/ap/archive.md#R64
    def test_walk2_w25_kept_kill_dropped_kill_then_stop_in_loop(self):
        # (a) Kept kill after a delete, dropped kill after a further delete,
        # then a Stop inside the loop before any new delete: record must be exact.
        ap = _load_module("ap_archive_walk_mod", ARCHIVE_PATH)
        scenario = {
            "units": [
                {"sid": UUIDS[0], "n_files": 1, "special": "none", "word": None},
                {"sid": UUIDS[1], "n_files": 2, "special": "none", "word": None},
            ],
        }
        events = [
            # Run 1: unit 0 deletes f0.txt (hook 12), kept kill at db open_inodes (hook 13).
            {"at_hook": 13, "kind": "kill", "unit_idx": 0, "file_idx": 0},
            # Run 2: unit 0 deletes db (hook 28), dropped kill at unit 1 active (hook 29).
            {"at_hook": 29, "kind": "kill", "unit_idx": 1, "file_idx": 1},
            # Run 3: unit 0 enters active (hook 32), stop written; unit 0 has no files left,
            # so unit 1 hits STOP before any new delete.
            {"at_hook": 32, "kind": "stop", "unit_idx": 0, "file_idx": 0},
        ]
        stats = {"kill_dropped_excused": 0, "runs": []}
        res = _run_walk2(ap, scenario, events, stats=stats)
        self.assertIsNone(res, f"Walk 2 kept->dropped->stop scenario failed: {res}")
        self.assertEqual(len(stats["runs"]), 4, f"unexpected runs: {stats['runs']}")
        r1, r2, r3, r4 = stats["runs"]
        # Run 1: kept kill after deleting f0.txt
        self.assertEqual(r1["phase"], "main")
        self.assertEqual(r1["end"], "kept_kill")
        self.assertTrue(r1["entered_save"])
        self.assertEqual((r1["deleted_before"], r1["deleted_after"]), (0, 1))
        self.assertEqual(r1["rec_deleted"], 1)
        self.assertEqual(r1["rec_bytes_freed"], r1["bytes_after"])
        # Run 2: dropped kill after deleting db (unit 0 complete)
        self.assertEqual(r2["phase"], "main")
        self.assertEqual(r2["end"], "dropped_kill")
        self.assertTrue(r2["entered_save"])
        self.assertEqual((r2["deleted_before"], r2["deleted_after"]), (1, 2))
        self.assertEqual(r2["rec_deleted"], 1)
        self.assertLess(r2["rec_bytes_freed"], r2["bytes_after"])
        # Run 3: Stop inside the loop before any new delete; record must name exact counts
        self.assertEqual(r3["phase"], "main")
        self.assertEqual(r3["end"], "stop:stopped")
        self.assertTrue(r3["entered_save"])
        self.assertTrue(r3["excuse_at_start"])
        self.assertEqual((r3["deleted_before"], r3["deleted_after"]), (2, 2))
        self.assertEqual(r3["rec_state"], "restorable")
        self.assertEqual(r3["rec_deleted"], 2)
        self.assertEqual(r3["rec_bytes_freed"], r3["bytes_after"])
        # Calm follow-up closes cleanly with exact totals
        self.assertEqual(stats["kill_dropped_excused"], 0)
        self.assertEqual(r4["phase"], "calm")
        self.assertEqual(r4["end"], "ok")
        self.assertEqual(stats["last_final_state"], "restorable")
        self.assertEqual(stats["last_end_state"], "closed")
        self.assertEqual(stats["last_end_deleted"], 5)
        self.assertEqual(stats["last_end_deleted"], stats["last_actual_deleted"])
        self.assertEqual(stats["last_end_bytes_freed"], stats["last_actual_bytes"])

    # spec: specs/ap/archive.md#R64
    def test_walk2_w25_dropped_kill_then_kept_kill_before_try(self):
        # (b) Dropped kill after a delete, then a kept kill before the try (first ont_raw):
        # no violation, and the calm run ends exact.
        ap = _load_module("ap_archive_walk_mod", ARCHIVE_PATH)
        scenario = {
            "units": [
                {"sid": UUIDS[0], "n_files": 1, "special": "none", "word": None},
            ],
        }
        events = [
            # Run 1: unit 0 deletes f0.txt (hook 12), dropped kill at db open_inodes (hook 13).
            {"at_hook": 13, "kind": "kill", "unit_idx": 0, "file_idx": 1},
            # Run 2: kept kill in first ont_raw (hook 14), before the try.
            {"at_hook": 14, "kind": "kill", "unit_idx": 0, "file_idx": 0},
        ]
        stats = {"kill_dropped_excused": 0, "runs": []}
        res = _run_walk2(ap, scenario, events, stats=stats)
        self.assertIsNone(res, f"Walk 2 dropped->kept-before-try scenario failed: {res}")
        self.assertEqual(len(stats["runs"]), 3, f"unexpected runs: {stats['runs']}")
        r1, r2, r3 = stats["runs"]
        # Run 1: dropped kill after deleting f0.txt
        self.assertEqual(r1["phase"], "main")
        self.assertEqual(r1["end"], "dropped_kill")
        self.assertTrue(r1["entered_save"])
        self.assertEqual((r1["deleted_before"], r1["deleted_after"]), (0, 1))
        self.assertIsNone(r1["rec_deleted"])
        # Run 2: kept kill before the try; excuse active, nothing new deleted or saved
        self.assertEqual(r2["phase"], "main")
        self.assertEqual(r2["end"], "kept_kill")
        self.assertFalse(r2["entered_save"])
        self.assertTrue(r2["excuse_at_start"])
        self.assertEqual((r2["deleted_before"], r2["deleted_after"]), (1, 1))
        self.assertIsNone(r2["rec_deleted"])
        # Run 3: calm follow-on run finishes closed with exact totals
        self.assertEqual(r3["phase"], "main")
        self.assertEqual(r3["end"], "ok")
        self.assertTrue(r3["entered_save"])
        self.assertEqual((r3["deleted_before"], r3["deleted_after"]), (1, 2))
        self.assertEqual(r3["rec_state"], "closed")
        self.assertEqual(stats["last_final_state"], "closed")
        self.assertEqual(stats["last_end_state"], "closed")
        self.assertEqual(stats["last_end_deleted"], 2)
        self.assertEqual(stats["last_end_deleted"], stats["last_actual_deleted"])
        self.assertEqual(stats["last_end_bytes_freed"], stats["last_actual_bytes"])

    # spec: specs/ap/archive.md#R64
    def test_walk2_w27_mark_on_interrupt_and_first_unlink_failure(self):
        ap = _load_module("ap_archive_walk_mod", ARCHIVE_PATH)

        def read_last_record(log_path, rid):
            last = None
            with open(log_path, "rb") as f:
                for raw in f:
                    try:
                        r = json.loads(raw)
                    except ValueError:
                        continue
                    if isinstance(r, dict) and r.get("id") == rid:
                        last = r
            return last

        def has_mark(r):
            if not isinstance(r, dict):
                return False
            if r.get("state") == "restorable":
                pb = r.get("prune_begun")
                return isinstance(pb, str) and bool(pb.strip())
            if r.get("state") == "pruned":
                pp = r.get("prune_policy_id")
                return isinstance(pp, str) and bool(pp.strip())
            return False

        def run_case(mode, initial_prune_begun=None):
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
                Path(recip).write_bytes(b"FAKE-KEY")
                cfg = os.path.join(root, "backup.json")
                Path(cfg).write_bytes(json.dumps({"recipient": recip, "remote": "testremote:enc"}).encode())
                held_path = os.path.join(state_dir, "held-paths.json")
                Path(held_path).write_bytes(json.dumps({"schema_version": 1, "held": []}).encode())
                os.chmod(held_path, 0o600)

                sid = UUIDS[0]
                cli = os.path.join(agy_root, "acct1", ".gemini", "antigravity-cli")
                db = os.path.join(cli, "conversations", f"{sid}.db")
                brain = os.path.join(cli, "brain", sid)
                os.makedirs(os.path.dirname(db), exist_ok=True)
                os.makedirs(brain, exist_ok=True)
                uri = f"file://{neutral}".encode("utf-8")
                conn = sqlite3.connect(db)
                conn.execute("CREATE TABLE trajectory_metadata_blob (data BLOB)")
                conn.execute("INSERT INTO trajectory_metadata_blob (data) VALUES (?)", (_varint(len(uri)) + uri,))
                conn.commit()
                conn.close()
                os.chmod(db, 0o600)
                os.utime(db, (OLD_TS, OLD_TS))
                fp = os.path.join(brain, "f0.txt")
                Path(fp).write_bytes(b"payload-0")
                os.chmod(fp, 0o600)
                os.utime(fp, (OLD_TS, OLD_TS))

                rows = []
                for p in (fp, db):
                    st = os.lstat(p)
                    rows.append({
                        "path": p[1:] if p.startswith("/") else p,
                        "size": st.st_size,
                        "mtime_ns": st.st_mtime_ns,
                        "st_ino": st.st_ino,
                        "ctime_ns": st.st_ctime_ns,
                        "sha256": hashlib.sha256(Path(p).read_bytes()).hexdigest(),
                    })
                rows.sort(key=lambda r: r["path"])
                rid = "agy-sessions-older-1d-20261220T080000Z-abcdef02"
                man_bytes = "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows).encode()
                man_path = os.path.join(state_dir, f"{rid}.manifest.gz")
                with gzip.open(man_path, "wb") as gz:
                    gz.write(man_bytes)
                os.chmod(man_path, 0o600)
                rec = {
                    "id": rid,
                    "class": "agy-sessions",
                    "state": "restorable",
                    "cutoff": "2026-12-19T08:00:00Z",
                    "sessions": 1,
                    "files": len(rows),
                    "bytes": sum(r["size"] for r in rows),
                    "links_skipped": 0,
                    "remote": f"testremote:vps-agy-sessions-enc/{rid}.tar.zst.gpg",
                    "remote_id": "drive-id-1",
                    "md5": "0123456789abcdef0123456789abcdef",
                    "remote_bytes": 1234,
                    "sha256": hashlib.sha256(man_bytes).hexdigest(),
                    "recipient_sha256": "deadbeef",
                }
                if initial_prune_begun is not None:
                    rec["prune_begun"] = initial_prune_begun
                log_path = os.path.join(state_dir, "log.jsonl")
                Path(log_path).write_text(json.dumps(rec) + "\n", encoding="utf-8")

                policy = _policy_obj("pol-ok", mode="enforce")
                listing = [{
                    "Name": f"{rid}.tar.zst.gpg",
                    "ID": "drive-id-1",
                    "Size": 1234,
                    "Hashes": {"md5": "0123456789abcdef0123456789abcdef"},
                }]
                real_unlink = os.unlink
                seen_marks = []
                unlinked = []
                unlinked_sizes = []
                created_states = []
                real_state_cls = ap.State

                class _TrackedState(real_state_cls):
                    def __init__(self):
                        super().__init__()
                        created_states.append(self)

                def w_unlink(name, *args, dir_fd=None, **kwargs):
                    if dir_fd is not None and not os.path.isabs(name):
                        full_dir = os.readlink(f"/proc/self/fd/{dir_fd}")
                        full_path = os.path.join(full_dir, name)
                        if full_path in (fp, db):
                            seen_marks.append(read_last_record(log_path, rid))
                            if mode == "fail_first_unlink" and not unlinked:
                                raise PermissionError(13, "denied")
                            if len(unlinked) == 1:
                                if mode == "exception_before_second":
                                    raise RuntimeError("boom")
                                if mode == "signal_before_second":
                                    os.kill(os.getpid(), signal.SIGTERM)
                                if mode == "stop_before_second":
                                    raise ap.Stop(3, "stopped")
                            fsize = os.stat(name, dir_fd=dir_fd, follow_symlinks=False).st_size
                            ret = real_unlink(name, *args, dir_fd=dir_fd, **kwargs)
                            unlinked.append(full_path)
                            unlinked_sizes.append(fsize)
                            if mode == "exception_after_delete":
                                raise RuntimeError("boom")
                            if mode == "signal_after_delete":
                                os.kill(os.getpid(), signal.SIGTERM)
                            if mode == "stop_after_delete":
                                raise ap.Stop(3, "stopped")
                            return ret
                    return real_unlink(name, *args, dir_fd=dir_fd, **kwargs)

                def w_ont_raw(args, body, role_env=None):
                    oid = body.get("id") or {}
                    if oid.get("object_type") == "standing_prune_policy":
                        return "ok", {"status": "ok", "result": {"objects": [policy]}}
                    return "refused", {"code": "unavailable"}

                env_patch = {
                    "AP_ARCHIVE_STATE": state_dir,
                    "AP_BACKUP_CONFIG": cfg,
                    "AP_ARCHIVE_PROC": proc_dir,
                    "AP_ARCHIVE_AGY_ACCOUNTS": agy_root,
                    "AP_ARCHIVE_NOW": "",
                }
                prev_sig = signal.getsignal(signal.SIGTERM)
                caught = None
                try:
                    signal.signal(signal.SIGTERM, ap._on_signal)
                    with mock.patch.dict(os.environ, env_patch, clear=False), \
                         mock.patch.object(ap, "State", _TrackedState), \
                         mock.patch.object(os, "unlink", side_effect=w_unlink), \
                         mock.patch.object(ap, "ont_raw_envelope", side_effect=w_ont_raw), \
                         mock.patch.object(ap, "ont_fn", return_value=("ok", "ok")), \
                         mock.patch.object(ap, "list_remote", return_value=listing), \
                         mock.patch.object(ap, "now_utc", return_value=datetime.datetime(2026, 12, 26, 8, 0, 0, tzinfo=datetime.timezone.utc)):
                        ap.do_prune_policy(rid, {
                            "--policy": "pol-ok",
                            "--client": "c1",
                            "--agent": "a1",
                            "--session": "s1",
                        })
                except BaseException as exc:
                    caught = exc
                finally:
                    signal.signal(signal.SIGTERM, prev_sig)
                    for st_obj in created_states:
                        st_obj.unlock()
                return caught, unlinked, seen_marks, read_last_record(log_path, rid), unlinked_sizes

        for mode, exc_type in (
            ("exception_after_delete", RuntimeError),
            ("signal_after_delete", SystemExit),
            ("stop_after_delete", ap.Stop),
        ):
            caught, unlinked, seen_marks, after_rec, _sizes = run_case(mode)
            self.assertIsInstance(caught, exc_type, f"{mode}: got {caught!r}")
            self.assertEqual(len(unlinked), 1, f"{mode}: expected 1 unlink, got {unlinked}")
            self.assertTrue(has_mark(seen_marks[0]), f"{mode}: unlink lacked mark: {seen_marks[0]}")
            self.assertTrue(has_mark(after_rec), f"{mode}: post-run record lacked mark: {after_rec}")
            if mode == "signal_after_delete":
                self.assertEqual(caught.code, 128 + signal.SIGTERM)

        for mode, exc_type in (
            ("exception_before_second", RuntimeError),
            ("signal_before_second", SystemExit),
            ("stop_before_second", ap.Stop),
        ):
            caught, unlinked, seen_marks, after_rec, unlinked_sizes = run_case(mode)
            self.assertIsInstance(caught, exc_type, f"{mode}: got {caught!r}")
            self.assertEqual(len(unlinked), 1, f"{mode}: expected 1 unlink, got {unlinked}")
            self.assertTrue(has_mark(seen_marks[0]), f"{mode}: unlink lacked mark: {seen_marks[0]}")
            self.assertTrue(has_mark(after_rec), f"{mode}: post-run record lacked mark: {after_rec}")
            self.assertEqual(after_rec.get("deleted"), 1, f"{mode}: deleted={after_rec.get('deleted')!r}")
            self.assertEqual(after_rec.get("bytes_freed"), unlinked_sizes[0], f"{mode}: bytes_freed={after_rec.get('bytes_freed')!r} != {unlinked_sizes[0]}")
            if mode == "signal_before_second":
                self.assertEqual(caught.code, 128 + signal.SIGTERM)

        caught, unlinked, _seen, after_rec, _sizes = run_case("fail_first_unlink")
        self.assertIsInstance(caught, ap.Stop)
        self.assertEqual(caught.code, "delete_failed")
        self.assertEqual(unlinked, [])
        self.assertFalse(has_mark(after_rec), f"expected no mark after failed first unlink: {after_rec}")
        self.assertIsNone(after_rec.get("prune_begun"))

        caught, unlinked, _seen, after_rec, _sizes = run_case("fail_first_unlink", initial_prune_begun="pol-prev")
        self.assertIsInstance(caught, ap.Stop)
        self.assertEqual(caught.code, "delete_failed")
        self.assertEqual(unlinked, [])
        self.assertEqual(after_rec.get("prune_begun"), "pol-prev")


    # spec: specs/ap/archive.md#R65
    def test_walk1_w14_healthy_begun_left_with_multiple_failing(self):
        log = {"f1": {"state": "pruned"}, "f2": {"state": "pruned"}, "h": {"state": "pruned"}}
        res = _check_healthy_begun_left(log, {"f1", "f2", "h"}, {"f1", "f2"})
        self.assertIsNotNone(res)
        self.assertEqual(res[0], "W1.4")
        for needle in ("h (state=pruned)", "f1 (state=pruned)", "f2 (state=pruned)"):
            self.assertIn(needle, res[1])
        log_ok = {"f1": {"state": "pruned"}, "f2": {"state": "restorable"}, "h": {"state": "restorable"}}
        self.assertIsNone(_check_healthy_begun_left(log_ok, {"f1", "f2", "h"}, {"f1", "f2"}))
        log_bad = {"f1": {"state": "restorable"}, "f2": {"state": "restorable"}, "h": {"state": "restorable"}}
        self.assertEqual(_check_healthy_begun_left(log_bad, {"f1", "f2", "h"}, {"f1", "f2"})[0], "W1.4")
        self.assertIsNone(_check_healthy_begun_left(log, {"h"}, set()))


if __name__ == "__main__":
    unittest.main()
