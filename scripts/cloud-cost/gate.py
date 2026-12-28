"""The gate of paid Google use: closed by watch.py at about 90 per cent of the credit, opened only by the owner's own typed word.
gate.py close [--config PATH] [--state-dir PATH]
    a hold on the host "cloud" (ap check, cloud-look, cloud-check, cloud-author refuse) and a floor over
    the configured Google credits that no Vertex batch can pass
gate.py open <act-rq-…> [--config PATH] [--state-dir PATH]
    the key of the current, verified request that holds his typed confirmation, said after the closing
gate.py status [--config PATH] [--state-dir PATH]
    prints open or closed"""
import argparse
import fcntl
import json
import os
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import query

NS = {"instance": "vps://palantirkc", "account": "root"}
EFFECT = "Paid Google use until the owner confirms the cost report"
WHO = {"agent": "lead-opus56-brain", "session": "cloud-cost-gate", "role": "lead"}
DEFAULT_POOLS = ("gcp-gdp-monthly", "gcp-free-trial")
USUAL, SHUT = 10_000_000, 1_000_000_000  # one floor for both readers: ap check compares each pool (check.md R35), ap-batch-vertex the sum
env = {k: v for k, v in os.environ.items() if k not in ("ONT_ROLE", "ONT_AGENT")}


def ont(args, body):
    r = subprocess.run(["ont"] + args, input=json.dumps(body), capture_output=True, text=True, timeout=60, env=env)
    d = json.loads(r.stdout or "{}")
    if r.returncode or d.get("status") != "ok":
        sys.exit("gate: %s refused: %s" % (body.get("action_type", args), r.stdout[:500] or r.stderr[:300]))
    return d["result"]


def apply(kind, params, rid):
    return ont(["action", "apply"], {"action_type": kind, "parameters": params, "request_id": rid, **WHO})


def active_holds():
    return ont(["search"], {"object_type": "hold", "where": {"all": [{"eq": ["status", "active"]}, {"eq": ["effect", EFFECT]}]}, "limit": 10})["objects"]


def hold():
    objs = active_holds()
    return objs[0]["id"] if objs else None


def verify_request(request_key):
    objs = ont(["get"], {"id": {"object_type": "request", "namespace": NS, "native_key": request_key}}).get("objects") or []
    if not objs:
        sys.exit("gate: request %s not found" % request_key)
    obs = objs[0].get("observations") or []
    head = [o for o in obs if o.get("revision") == objs[0].get("head")] or obs[-1:]
    fields = {k: v.get("value") for k, v in head[0].get("fields", {}).items() if v.get("kind") == "value"}
    if fields.get("status") != "current" or fields.get("words_verified") is not True or not fields.get("record") or fields.get("kind") not in ("order", "decision", "answer"):
        sys.exit("gate: request %s is not a current verified order/decision/answer" % request_key)


def pools_from_config(cfg_path):
    try:
        cfg = query.load_config(cfg_path)
    except RuntimeError:
        return DEFAULT_POOLS
    found = [c["pool"] for c in cfg["credits"].values() if isinstance(c.get("pool"), str) and c["pool"]]
    return tuple(dict.fromkeys(found)) or DEFAULT_POOLS


def floors(value, pools):
    if value not in (USUAL, SHUT):
        sys.exit("gate: only the usual floor or the closing one: any other also stops ap check")
    f = query.feed()
    for p in pools:
        row = f.store_row(p)
        if not row:
            sys.exit("gate: pool %s cannot be read" % p)
        if row.get("budget_floor_usd_micros") == value:
            continue
        item = {**{k: row[k] for k in ("provider", "pool_kind", "remaining_pct", "remaining_units", "priority", "notes", "expires_at") if row.get(k) is not None}, "pool": p, "budget_floor_usd_micros": value}
        apply("upsert_credit_pool", f.request_of(item)["parameters"], "cost-gate-%s-%d-%d" % (p, value, time.time()))


def closed(pools):
    f = query.feed()
    return bool(hold()) and all((f.store_row(p) or {}).get("budget_floor_usd_micros") == SHUT for p in pools)


def is_open(pools):
    f = query.feed()
    return (not hold()) and all((f.store_row(p) or {}).get("budget_floor_usd_micros") == USUAL for p in pools)


def main(argv=None):
    ap = argparse.ArgumentParser(add_help=False)
    ap.add_argument("cmd", nargs="?")
    ap.add_argument("request_key", nargs="?")
    ap.add_argument("--config", default=None)
    ap.add_argument("--state-dir", default=None)
    args = ap.parse_args(argv)
    state_dir = query.state_dir_path(args.state_dir)
    pools = pools_from_config(args.config)
    cmd = args.cmd or ""
    if cmd not in ("close", "open", "status") or (cmd == "open" and not args.request_key):
        sys.exit(__doc__)
    if cmd == "open" and (not args.request_key.startswith("act-rq-") or len(args.request_key) < 15):
        sys.exit("gate: open requires a valid act-rq-... request key")

    lock_fh = None
    lock_ok = True
    if cmd in ("close", "open"):
        try:
            os.makedirs(state_dir, exist_ok=True)
            lock_fh = open(os.path.join(state_dir, "gate.lock"), "a+", encoding="utf-8")
            fcntl.flock(lock_fh.fileno(), fcntl.LOCK_EX)
        except OSError as exc:
            lock_ok = False
            if lock_fh is not None:
                lock_fh.close()
                lock_fh = None
            query.say(f"gate: lock unavailable: {exc}", file=sys.stderr)
    try:
        if cmd == "close":
            if not hold():
                apply(
                    "set_hold",
                    {
                        "effect": EFFECT,
                        "scope": "cloud VM and Vertex batches; the PC, this server and the subscriptions go on",
                        "subject": {"object_type": "host", "namespace": NS, "native_key": "cloud"},
                        "until": "the owner types that he has checked the cost report",
                    },
                    "cost-gate-close-%d" % time.time(),
                )
            floors(SHUT, pools)
            ok = closed(pools)
            query.say("closed" if ok else "half closed")
            return 0 if (ok and lock_ok) else 1
        elif cmd == "open":
            holds = active_holds()
            if not holds:
                verify_request(args.request_key)
            for idx, obj in enumerate(holds):
                h = obj["id"]
                suffix = "" if idx == 0 else f"-{idx}"
                word = apply(
                    "grant_owner_word",
                    {"act_class": "hold_lift", "hold": h, "request": {"object_type": "request", "namespace": NS, "native_key": args.request_key}},
                    "cost-gate-word-" + args.request_key[7:39] + suffix,
                )
                w = next((e["id"] for e in word["edits"] if e["id"]["object_type"] == "owner_word"), None)
                if w is None:
                    sys.exit("gate: grant_owner_word returned no owner_word edit")
                apply("lift_hold", {"hold": h, "owner_word": w, "reason": "the owner confirmed the cost report"}, "cost-gate-lift-" + args.request_key[7:39] + suffix)
            floors(USUAL, pools)
            try:
                os.makedirs(state_dir, exist_ok=True)
                opened = os.path.join(state_dir, "opened")
                tmp = f"{opened}.{os.getpid()}.tmp"
                with open(tmp, "w", encoding="utf-8") as fh:
                    fh.write(str(int(time.time())))
                os.replace(tmp, opened)
            except OSError as exc:
                lock_ok = False
                query.say(f"gate: opened marker not written: {exc}", file=sys.stderr)
            ok = is_open(pools)
            query.say("open" if ok else "half closed")
            return 0 if (ok and lock_ok) else 1
        else:
            query.say("closed" if closed(pools) else "open" if is_open(pools) else "half closed")
            return 0
    finally:
        if lock_fh is not None:
            lock_fh.close()


if __name__ == "__main__":
    sys.exit(main())
