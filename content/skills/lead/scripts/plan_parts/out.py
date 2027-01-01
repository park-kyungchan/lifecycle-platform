"""plan out <plan.json>: hands ready pieces to machines, tracks leases in the ledger, and has back.take judge answers."""
import json, math, shlex, subprocess, time
from collections import Counter
from pathlib import Path
from . import back, common, words

# Exit code is written last via rename so a reader never sees a partial file after a crash.
_WRAPPER = ('req=$1; rec=$2; err=$3; ext=$4; shift 4; "$@" <"$req" >"$rec" 2>"$err"; '
            'code=$?; printf "%s\\n" "$code" >"$ext.tmp" && mv -f "$ext.tmp" "$ext"')
def _read_state(events, by_id):
    """Derives leases and piece status from the ledger; ignores pieces the current plan no longer names."""
    given, ended, taken, yours, red_counts, red_pairs, last_red = {}, {}, set(), set(), {}, set(), {}
    for event in events:
        kind = event.get("event")
        if kind == "given": given[event["lease"]] = event
        elif kind == "ended": ended[event["lease"]] = event.get("how")
        elif kind in ("taken", "red", "yours") and (pid := event.get("piece")) in by_id:
            if kind == "taken": taken.add(pid)
            elif kind == "red":
                red_counts[pid] = red_counts.get(pid, 0) + 1
                red_pairs.add((pid, event.get("lease")))
                last_red[pid] = (event.get("code", ""), event.get("detail", ""))
            else: yours.add(pid)
    # Two red lines alone mean red_twice even after a crash between the second red and yours.
    return given, ended, taken, yours | {pid for pid, n in red_counts.items() if n >= 2}, red_pairs, last_red
def _next_lease(state):
    number = 1
    while (state / f"L{number}").exists(): number += 1
    return f"L{number}"
def _build_order(plan, hand, pieces, last_red):
    """Formats order.md without naming the answer file or mentioning sealed tests."""
    lines = ["FRONT END: none" if len(pieces) == 1 else "/swarm FRONT END: none", f"Outcome: {plan['outcome']}"]
    for piece in pieces:
        lines.extend([f"Piece: {piece['id']}", f"Files: {', '.join(piece['files'])}",
                      f"Make: {piece['make']}", f"Test: {shlex.join(piece['test'])}"])
        if piece["id"] in last_red:
            code, detail = last_red[piece["id"]]
            lines.append(f"Red before: {code}: {detail.strip()}")
    lines.append(f"Never touch: {', '.join(plan['tests'] + plan['promises'] + plan['untouched'])}")
    lines.extend(f"Stop: {sign}" for sign in plan["stop"])
    lines.append("If a stop sign holds, stop and answer with the line: STOP <id>: <sign>")
    if len(pieces) > 1:
        one = json.dumps(hand["one"], ensure_ascii=False)
        lines.append(f"Swarm: one worker for each piece on the model of {one}, one verifier who runs the tests, no narrator.")
    return "\n".join(lines) + "\n"
def _give(state, plan, by_id, hand, pieces, taken, last_red):
    """Prepares a lease directory, records given before launch, and starts the hand in its own session."""
    lease = _next_lease(state)
    lease_dir = state / lease
    tree, order_path, req_path = lease_dir / words.TREE, lease_dir / words.ORDER, lease_dir / words.REQUEST
    common.clean_copy(plan["repo"], plan["base"], tree)
    stands_on = [piece["id"] for piece in plan["pieces"] if piece["id"] in taken]
    for pid in stands_on: common.lay(state, tree, by_id[pid])
    if stands_on: common.commit_all(tree)
    order_path.write_text(_build_order(plan, hand, pieces, last_red), encoding="utf-8")
    request = {**hand["request"], **(hand["one"] if len(pieces) == 1 else hand["many"])}
    limits = dict(request.get("limits", {})) if isinstance(request.get("limits"), dict) else {}
    # ap run expects limits.scratch to be an unused path beside cwd.
    limits["scratch"] = str(lease_dir / "scratch")
    request.update({"cwd": str(tree), "prompt": str(order_path), "out": str(lease_dir / words.ANSWER),
                    "timeout_seconds": math.ceil(plan["minutes"] * 60), "limits": limits})
    req_path.write_text(json.dumps(request, ensure_ascii=False), encoding="utf-8")
    until = time.time() + plan["minutes"] * 60 + hand["slack_seconds"]
    common.add(state, "given", lease=lease, hand=hand["name"], pieces=[p["id"] for p in pieces], stands_on=stands_on, until=until)
    cmd = ["sh", "-c", _WRAPPER, "plan-out", str(req_path), str(lease_dir / words.RECORD),
           str(lease_dir / words.ERRORS), str(lease_dir / words.EXIT), *hand["make"]]
    return subprocess.Popen(cmd, cwd=str(tree), stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL, start_new_session=True)
def _check_ended(state, by_id, given_by_lease, ended_by_lease, lost, now):
    for lease, given in given_by_lease.items():
        how = ended_by_lease.get(lease)
        if how in ("answered", "failed"): continue
        exit_path = state / lease / words.EXIT
        if exit_path.is_file():
            new_how = "answered" if exit_path.read_text(encoding="utf-8", errors="replace").strip() == "0" else "failed"
            common.add(state, "ended", lease=lease, how=new_how)
            ended_by_lease[lease] = new_how
            if new_how == "failed" and how is None:
                for pid in given["pieces"]:
                    if pid in by_id: lost[(given["hand"], pid)] += 1
        elif how is None and now >= given["until"]:
            common.add(state, "ended", lease=lease, how="vanished")
            ended_by_lease[lease] = "vanished"
            for pid in given["pieces"]:
                if pid in by_id: lost[(given["hand"], pid)] += 1
def _assign(makers, ready, used, lost):
    assigned, missing = {hand["name"]: [] for hand in makers}, Counter()
    for piece in ready:
        pid, needs = piece["id"], set(piece["needs"])
        candidates = [i for i, h in enumerate(makers)
                      if needs <= set(h["can"]) and lost[(h["name"], pid)] < 2 and used[h["name"]] + len(assigned[h["name"]]) < h["at_once"]]
        if candidates:
            pick = min(candidates, key=lambda i: (lost[(makers[i]["name"], pid)], used[makers[i]["name"]] + len(assigned[makers[i]["name"]]), i))
            assigned[makers[pick]["name"]].append(piece)
        else: missing["+".join(sorted(needs))] += 1
    return assigned, missing
def main(path):
    """Sends ready pieces to hands in a single loop until all are taken, one is Opus', or no hand can take more."""
    state = Path(f"{path}.d").resolve()
    with common.hold(state):
        plan = common.load_plan(path)
        checked = [event for event in common.ledger(state) if event.get("event") == "checked"]
        if not checked or checked[-1].get("digest") != common.digest(plan): raise words.Refused([("not_checked", "plan")])
        by_id, repo_name = {piece["id"]: piece for piece in plan["pieces"]}, common.repository(plan["repo"])
        lost, waiting_leases, procs, last_shortage = Counter(), set(), [], None
        while True:
            procs = [proc for proc in procs if proc.poll() is None]
            hands = common.load_hands()
            given_by_lease, ended_by_lease, taken, yours, red_pairs, last_red = _read_state(common.ledger(state), by_id)
            _check_ended(state, by_id, given_by_lease, ended_by_lease, lost, time.time())
            waiting_pieces = set()
            for lease, given in given_by_lease.items():
                if ended_by_lease.get(lease) != "answered": continue
                todo = [pid for pid in given["pieces"] if pid in by_id and pid not in taken and pid not in yours and (pid, lease) not in red_pairs]
                if not todo: continue
                if lease in waiting_leases: waiting_pieces.update(todo)
                elif back.take(path, lease):
                    given_by_lease, ended_by_lease, taken, yours, red_pairs, last_red = _read_state(common.ledger(state), by_id)
                else: waiting_leases.add(lease); waiting_pieces.update(todo)
            if set(by_id) <= taken: return words.DONE
            out_pieces, used = set(), Counter()
            for lease, given in given_by_lease.items():
                if ended_by_lease.get(lease) is None:
                    for pid in given["pieces"]:
                        if pid in by_id: out_pieces.add(pid); used[given["hand"]] += 1
            ready = [p for p in plan["pieces"] if p["id"] not in taken and p["id"] not in yours
                     and p["id"] not in out_pieces and p["id"] not in waiting_pieces and all(d in taken for d in p["after"])]
            makers = [h for h in hands if h["at_once"] > 0 and repo_name not in {n.lower() for n in h["never"]}
                      and not ("gemini" in h["can"] and (repo_name is None or repo_name in words.PUPILS))]
            assigned, missing = _assign(makers, ready, used, lost)
            found = sum(len(pieces) for pieces in assigned.values())
            if missing:
                line = f"{len(ready)} ready, {found} hands, missing: " + ", ".join(f"{n} with {need}" for need, n in sorted(missing.items()))
                if line != last_shortage: print(line, flush=True); last_shortage = line
            else: last_shortage = None
            for hand in makers:
                if assigned[hand["name"]]: procs.append(_give(state, plan, by_id, hand, assigned[hand["name"]], taken, last_red))
            if not out_pieces and found == 0: return words.OPUS if (yours & set(by_id)) else words.AGAIN
            time.sleep(0.1)
