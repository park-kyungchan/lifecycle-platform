#!/usr/bin/env python3
"""Rank the pools by room in absolute terms, not by percent.
Usage: ap status --quota | pool-room.py
The capacity of each account is quota_routing.capacity of /etc/agent-platform/policy.json (the owner's file; 1 when an
account is not listed): a Claude or agy window holds about five times a codex window. A reading whose reset has passed counts as full. Prints one line a pool
and window, most room first and pools without a live reading last; the first line of a window kind is the pool to use for work of that length.
Use this instead of a ranking by percent."""
import json, sys, datetime
try: cap = json.load(open("/etc/agent-platform/policy.json"))["quota_routing"]["capacity"]
except Exception: cap = {}
d = json.load(sys.stdin); now = datetime.datetime.now(datetime.timezone.utc); rows = []
short = {"5h", "five_hour", "primary"}
for acc in d["accounts"]:
    for win in acc["windows"]:
        pct = win.get("remaining_percent")
        if pct is None: continue
        r = win.get("resets_at")
        if r and datetime.datetime.fromisoformat(r.replace("Z", "+00:00")) < now: pct = 100.0
        pool = win.get("pool") or acc["runtime"]
        if acc["runtime"] == "agy" and "Gemini" not in pool: continue  # the agy Claude/GPT pool is not routed for sweeps
        kind = "short" if win["window"] in short else "week"
        live = acc.get("status", "live") == "live"
        rows.append((kind, pct * float(cap.get(acc["account"], 1.0)) / 100.0, acc["runtime"], acc["account"].split("/")[-1], round(pct, 1), r or "-", live, acc.get("read_at")))
for kind in ("week", "short"):
    for row in sorted((x for x in rows if x[0] == kind), key=lambda x: (not x[6], -x[1])):
        print(f"{row[0]:5} room={row[1]:.2f}  {row[2]:6} {row[3]:16} {row[4]:5}%  resets {row[5]}" + ("" if row[6] else f"  NOT LIVE, read {row[7]}"))
