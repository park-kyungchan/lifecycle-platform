"""The gate of paid Google use: closed by watch.py at about 90 per cent of the credit, opened only by the owner's own typed word.
gate.py close [--config PATH] [--state-dir PATH]
    a hold on the host "cloud" (ap check, cloud-look, cloud-check, cloud-author refuse) and a floor over
    the configured Google credits that no Vertex batch can pass
gate.py open <act-rq-…> [--config PATH] [--state-dir PATH]
    the key of the current, verified request that holds his typed confirmation, said after the closing
gate.py status [--config PATH] [--state-dir PATH]
    prints open or closed"""
import argparse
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


def hold():
    for o in ont(["search"], {"object_type": "hold", "where": {"all": [{"eq": ["status", "active"]}, {"eq": ["effect", EFFECT]}]}, "limit": 5})["objects"]:
        return o["id"]
    return None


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
    elif cmd == "open" and args.request_key:
        h = hold()
        if h:
            word = apply(
                "grant_owner_word",
                {"act_class": "hold_lift", "hold": h, "request": {"object_type": "request", "namespace": NS, "native_key": args.request_key}},
                "cost-gate-word-" + args.request_key[7:39],
            )
            w = next(e["id"] for e in word["edits"] if e["id"]["object_type"] == "owner_word")
            apply("lift_hold", {"hold": h, "owner_word": w, "reason": "the owner confirmed the cost report"}, "cost-gate-lift-" + args.request_key[7:39])
        floors(USUAL, pools)
        os.makedirs(state_dir, exist_ok=True)
        opened = os.path.join(state_dir, "opened")
        tmp = f"{opened}.{os.getpid()}.tmp"
        with open(tmp, "w", encoding="utf-8") as fh:
            fh.write(str(int(time.time())))
        os.replace(tmp, opened)
    elif cmd != "status":
        sys.exit(__doc__)
    print("closed" if closed(pools) else "open" if not hold() else "half closed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
