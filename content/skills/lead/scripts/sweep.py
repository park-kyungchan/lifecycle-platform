#!/usr/bin/env python3
"""Run read-only sweeps as stages (ap run) and wait for them under a quota guard.
Usage: sweep.py <out-dir> <runtime> <model> <account> <name>=<prompt.md> [<name>=<prompt.md> ...] [--ro DIR]... [--cwd DIR] [--floor PCT]
                [--scratch-root DIR]
  --cwd: the stage's directory (default: the lifecycle-platform checkout, read only); --scratch-root: where each stage's
  scratch directory is made (default /var/tmp/ap-run-scratch); a sweep this script stops has its scratch removed.
  runtime/model/account: pick with pool-room.py; counting goes to the low tier, judgment over code to the high tier.
What it does: writes <out-dir>/prompts/<name>.request.json (role reviewer, expect first line "Sweep: *", scratch that must not
exist), starts each with ap run, then every 45 s polls the runs and reads ap status --quota; when the short window of that
runtime falls under --floor (default 22) while two or more sweeps still run, it stops the newest one. At the end it prints one
line a sweep: state, tokens, bytes of the answer, and flags an answer under 2,000 bytes or a run with no tool call as NO WORK
(a stage can end ok without working): change the prompt before running it again.
A prompt must say: read-only, no credentials or private text, the question, the evidence paths, the form of the answer
(first line, at most N lines, path:line for each claim, "not verified" where not checked), a scratch directory for its
scripts, and "start by running commands"."""
import json, os, subprocess, sys, time
import shutil
a = sys.argv[1:]; out, runtime, model, account = a[:4]; rest = a[4:]; out = os.path.abspath(out)
ro, cwd, floor, jobs, sroot = [out], "/root/workspace/platforms/lifecycle-platform", 22.0, [], "/var/tmp/ap-run-scratch"
i = 0
while i < len(rest):
    if rest[i] == "--ro": ro.append(os.path.abspath(rest[i + 1])); i += 2
    elif rest[i] == "--cwd": cwd = os.path.abspath(rest[i + 1]); i += 2
    elif rest[i] == "--scratch-root": sroot = os.path.abspath(rest[i + 1]); i += 2
    elif rest[i] == "--floor": floor = float(rest[i + 1]); i += 2
    else: n, p = rest[i].split("=", 1); jobs.append((n, os.path.abspath(p))); i += 1
os.makedirs(f"{out}/prompts", exist_ok=True); os.makedirs(sroot, exist_ok=True); procs = {}; scratches = {}
for n, p in jobs:
    scratch = scratches[n] = f"{sroot}/sweep-{n}-{int(time.time())}"
    req = {"role": "reviewer", "runtime": runtime, "model": model, "effort": "high", "account": account, "cwd": cwd, "prompt": p,
           "out": f"{out}/{n}.md", "timeout_seconds": 2700, "expect": {"first_line": "Sweep: *"}, "permission_mode": "bypassPermissions",
           "limits": {"scratch": scratch, "read_only": ro + [cwd]}}
    rp = f"{out}/prompts/{n}.request.json"; json.dump(req, open(rp, "w"))
    procs[n] = subprocess.Popen(["ap", "run"], stdin=open(rp), stdout=open(f"{out}/prompts/{n}.stdout.json", "w"), stderr=subprocess.STDOUT)
def short_room():
    try:
        d = json.loads(subprocess.run(["ap", "status", "--quota"], capture_output=True, text=True, timeout=60).stdout)
        v = [w["remaining_percent"] for acc in d["accounts"] if acc.get("runtime") == runtime and acc.get("account") == account and acc.get("status") == "live"
             for w in acc.get("windows") or [] if w.get("remaining_percent") is not None
             and w.get("window") in ("5h", "five_hour", "primary") and (runtime != "agy" or "Gemini" in (w.get("pool") or ""))]
        return min(v) if v else None
    except Exception: return None
while True:
    live = [n for n, p in procs.items() if p.poll() is None]
    if not live: break
    room = short_room()
    print(time.strftime("%H:%M:%S", time.gmtime()), "running", ",".join(live), "short window", room, flush=True)
    if room is not None and room < floor and len(live) >= 2:
        n = live[-1]; procs[n].terminate(); procs[n].wait()
        shutil.rmtree(scratches[n], ignore_errors=True); print("stopped", n, "at", room, flush=True)
    time.sleep(45)
for n, _ in jobs:
    try: r = json.load(open(f"{out}/{n}.md.run.json"))
    except Exception: print(n, "no record"); continue
    size = os.path.getsize(f"{out}/{n}.md") if os.path.exists(f"{out}/{n}.md") else 0
    worked = any(x.get("worked") for x in r.get("attempts", []))
    print(n, r.get("state"), r.get("tokens"), size, "bytes", "" if worked and size >= 2000 else "NO WORK: change the prompt, do not rerun unchanged")
