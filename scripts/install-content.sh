#!/usr/bin/env bash
# Install content/ of this repository as the shared instructions of the host, or put a kept copy back.
#   scripts/install-content.sh install <commit>           from this checkout, which must be clean at <commit> on origin/main
#   scripts/install-content.sh backup [<commit>]          create, fsync, and verify a pre-mutation rollback bundle without mutating target
#   scripts/install-content.sh rollback <tarball>         a tarball this script wrote before an install
#   scripts/install-content.sh rollback-check <tarball>   every check of rollback that does not read the target;
#                                                         writes nothing; exit 0, or 2 with the line rollback prints
#   scripts/install-content.sh restore-symlinks <json>    checksum-verified restoration of exact symlink snapshot
#   scripts/install-content.sh verify-symlinks <json>     checksum-verified readback of live host symlinks vs snapshot
#   scripts/install-content.sh check                      read-only read-back of content/, hook keys, and skill symlinks;
#                                                         prints `same` (exit 0) or `differs <path> <reason>` (exit 1)
# The file list is content/SHA256SUMS when the commit holds it, or computed from the commit's Git tree of content/
# (no fixed skill list). Target ${AP_CONTENT_DST:-/root/.agents}; kept copies
# in ${AP_CONTENT_BACKUP_DIR:-/var/backups/agent-platform-content} (mode 0700; kept files mode 0600).
set -euo pipefail
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR
REPO=$(cd -- "$(dirname -- "$(realpath "$0")")/.." && pwd -P)
DST=${AP_CONTENT_DST:-/root/.agents}; DST=${DST%/}
BK=${AP_CONTENT_BACKUP_DIR:-/var/backups/agent-platform-content}
default_claude_settings() {
  python3 -I -B - <<'PY'
import json, os
dirs = ["/root/.claude"]
policy_path = "/etc/agent-platform/policy.json"
try:
    with open(policy_path, "r", encoding="utf-8") as fh:
        pol = json.load(fh)
    accounts = pol.get("accounts")
    if isinstance(accounts, dict):
        for k, vals in sorted(accounts.items()):
            if k == "claude" or k.startswith("claude/"):
                if isinstance(vals, list):
                    for d in vals:
                        if isinstance(d, str) and d.startswith("/") and d not in dirs:
                            dirs.append(d)
    reviews = pol.get("reviews")
    if isinstance(reviews, dict) and reviews.get("runtime") == "claude":
        acct = reviews.get("account")
        if isinstance(acct, str) and acct.startswith("/") and acct not in dirs:
            dirs.append(acct)
except Exception:
    pass
print(":".join(os.path.join(d.rstrip("/"), "settings.json") for d in dirs))
PY
}
# Preserve exact empty-vs-unset AP_CONTENT_DST and GEMINI_SKILLS default semantics (W11-R3-S1).
if [ -z "${AP_CONTENT_DST:-}" ]; then
  CLAUDE_SKILLS=${AP_CLAUDE_SKILLS_DIR-/root/.claude/skills}
  GEMINI_SKILLS=${AP_GEMINI_SKILLS_DIR-/root/.gemini/config/skills}
  CODEX_SKILLS=${AP_CODEX_SKILLS_DIR-/root/.codex/skills}
  AGY_ACCOUNTS=${AP_AGY_ACCOUNTS_DIR-/root/.agy-accounts}
  GEMINI_HOOKS=${AP_GEMINI_HOOKS_FILE-/root/.gemini/config/hooks.json}
  if [ "${AP_CLAUDE_SETTINGS_FILES+set}" = set ]; then
    CLAUDE_SETTINGS=$AP_CLAUDE_SETTINGS_FILES
  else
    CLAUDE_SETTINGS=$(default_claude_settings)
  fi
else
  CLAUDE_SKILLS=${AP_CLAUDE_SKILLS_DIR-}
  GEMINI_SKILLS=${AP_GEMINI_SKILLS_DIR-}
  CODEX_SKILLS=${AP_CODEX_SKILLS_DIR-}
  AGY_ACCOUNTS=${AP_AGY_ACCOUNTS_DIR-}
  GEMINI_HOOKS=${AP_GEMINI_HOOKS_FILE-}
  CLAUDE_SETTINGS=${AP_CLAUDE_SETTINGS_FILES-}
fi
CLAUDE_SKILLS=${CLAUDE_SKILLS%/}
GEMINI_SKILLS=${GEMINI_SKILLS%/}
CODEX_SKILLS=${CODEX_SKILLS%/}
AGY_ACCOUNTS=${AGY_ACCOUNTS%/}
refuse() { echo "refuse: $*" >&2; exit 2; }
stamp=$(date -u +%Y%m%dT%H%M%SZ)-$$
moved_old=(); placed=()
there() { [ -e "$1" ] || [ -L "$1" ]; }

# Shared single skill-path mutation inventory consumed identically by preflight, snapshot, sync, and check (W11-R3-S6, W11-R4-S6).
collect_managed_skill_dirs() {
  managed_skill_dirs=()
  local acct sdir gemini_real="" seen=""
  if [ -n "$GEMINI_SKILLS" ]; then
    gemini_real=$(realpath -m -- "$GEMINI_SKILLS" 2>/dev/null || printf '%s' "$GEMINI_SKILLS")
  fi
  add_skill_dir() {
    local d=$1 dreal
    [ -n "$d" ] || return 0
    d=${d%/}
    [ -n "$d" ] || return 0
    dreal=$(realpath -m -- "$d" 2>/dev/null || printf '%s' "$d")
    case "$seen" in *"|$d|"*) return 0 ;; esac
    case "$seen" in *"|$dreal|"*) return 0 ;; esac
    managed_skill_dirs+=("$d")
    seen="${seen}|$d||$dreal|"
  }
  add_skill_dir "$CLAUDE_SKILLS"
  add_skill_dir "$GEMINI_SKILLS"
  add_skill_dir "$CODEX_SKILLS"
  if [ -n "$AGY_ACCOUNTS" ] && [ -d "$AGY_ACCOUNTS" ]; then
    for acct in "$AGY_ACCOUNTS"/*; do
      [ -d "$acct/.gemini/config" ] || continue
      sdir="$acct/.gemini/config/skills"
      if [ -L "$sdir" ] && [ -n "$gemini_real" ]; then
        if [ "$(realpath -m -- "$sdir" 2>/dev/null || true)" = "$gemini_real" ]; then
          continue
        fi
      fi
      add_skill_dir "$sdir"
    done
  fi
}

# Collect hook targets as "<kind>:<path>" into the global array hook_targets.
collect_hook_targets() {
  hook_targets=()
  local acct hfile cfile gemini_real="" seen=""
  if [ -n "$GEMINI_HOOKS" ]; then
    hook_targets+=("agy:$GEMINI_HOOKS")
    gemini_real=$(realpath -m -- "$GEMINI_HOOKS" 2>/dev/null || printf '%s' "$GEMINI_HOOKS")
    seen="|$GEMINI_HOOKS|"
  fi
  if [ -n "$AGY_ACCOUNTS" ] && [ -d "$AGY_ACCOUNTS" ]; then
    for acct in "$AGY_ACCOUNTS"/*; do
      [ -d "$acct/.gemini/config" ] || continue
      hfile="$acct/.gemini/config/hooks.json"
      if [ -L "$hfile" ] && [ -n "$gemini_real" ]; then
        if [ "$(realpath -m -- "$hfile" 2>/dev/null || true)" = "$gemini_real" ]; then
          continue
        fi
      fi
      case "$seen" in *"|$hfile|"*) continue ;; esac
      hook_targets+=("agy:$hfile")
      seen="${seen}|$hfile|"
    done
  fi
  if [ -n "$CLAUDE_SETTINGS" ]; then
    local IFS=:
    local -a claude_arr
    read -r -a claude_arr <<< "$CLAUDE_SETTINGS"
    for cfile in "${claude_arr[@]}"; do
      [ -n "$cfile" ] || continue
      case "$seen" in *"|$cfile|"*) continue ;; esac
      hook_targets+=("claude:$cfile")
      seen="${seen}|$cfile|"
    done
  fi
}

# Python helper for safe raw-slice JSON merge, event-scoped canonical Claude hook matching,
# obsolete managed event removal, kept copies (mode 0600), read-back checks, and byte-identical rollback.
hooks_tool() {
  python3 -I -B - "$@" <<'PY'
import base64
import hashlib
import json
import os
import re
import stat
import sys
import tempfile

MANAGED_CLAUDE_EVENTS = ("UserPromptSubmit", "Stop", "SessionStart")

# Preserve exact existing request-hook ownership regex from scripts/install-content.sh:126 (W11-R4-S6).
AP_REQ_RE = re.compile(r"(?:^|[\s/])ap\s+request(?:$|\s|\|\||&&|;)")

SESSION_START_FAILURE_NOTICE = (
    "The first rules and holds could not be read: "
    "do reversible work in Git only; do not merge, deliver or delete."
)

SESSION_START_MANAGED_RE = re.compile(
    r"^\s*(?:"
    r"(?:bash\s+)?(?:'"
    r"/root/\.agents/skills/forest-keeper/scripts/fk-compact-hook\.sh'"
    r'|"/root/\.agents/skills/forest-keeper/scripts/fk-compact-hook\.sh"'
    r"|/root/\.agents/skills/forest-keeper/scripts/fk-compact-hook\.sh)"
    r"|(?:/usr/local/bin/)?ap\s+status\s+--brief(?:\s+2>&1\s*\|\|\s*true)?"
    r"|timeout\s+-k\s+2\s+10\s+/usr/local/bin/ap\s+status\s+--brief\s+2>&1\s*\|\|\s*echo\s+'"
    + re.escape(SESSION_START_FAILURE_NOTICE)
    + r"'"
    r")\s*$"
)


def is_managed_claude_hook(event: str, cmd: str) -> bool:
    if event in ("UserPromptSubmit", "Stop"):
        return bool(AP_REQ_RE.search(cmd))
    if event == "SessionStart":
        return bool(SESSION_START_MANAGED_RE.match(cmd))
    return False


def sha256_bytes(b: bytes) -> str:
    return hashlib.sha256(b).hexdigest()


def reject_dup_pairs(pairs):
    out = {}
    for k, v in pairs:
        if k in out:
            raise ValueError(f"duplicate key: {k}")
        out[k] = v
    return out


def strict_loads(text: str):
    return json.loads(text, object_pairs_hook=reject_dup_pairs)


def parse_top_level_object(text: str):
    strict_loads(text)
    dec = json.JSONDecoder()
    n = len(text)

    def skip_ws(pos: int) -> int:
        while pos < n and text[pos] in " \t\r\n":
            pos += 1
        return pos

    i = skip_ws(0)
    if i >= n or text[i] != "{":
        raise ValueError("not a JSON object")
    open_idx = i
    i = skip_ws(i + 1)
    members = []
    parsed = {}
    if i < n and text[i] == "}":
        close_idx = i
        if skip_ws(i + 1) != n:
            raise ValueError("trailing data")
        return parsed, members, open_idx, close_idx

    comma_before = None
    while True:
        i = skip_ws(i)
        if i >= n or text[i] != '"':
            raise ValueError("expected string key")
        key_start = i
        key, after_key = dec.raw_decode(text, i)
        if not isinstance(key, str):
            raise ValueError("key is not string")
        i = skip_ws(after_key)
        if i >= n or text[i] != ":":
            raise ValueError("expected colon")
        i = skip_ws(i + 1)
        val_start = i
        val, val_end = dec.raw_decode(text, i)
        parsed[key] = val
        member = {
            "key": key,
            "key_start": key_start,
            "val_start": val_start,
            "val_end": val_end,
            "comma_before": comma_before,
            "comma_after": None,
        }
        members.append(member)
        i = skip_ws(val_end)
        if i < n and text[i] == ",":
            member["comma_after"] = i
            comma_before = i
            i += 1
            continue
        if i < n and text[i] == "}":
            close_idx = i
            if skip_ws(i + 1) != n:
                raise ValueError("trailing data")
            return parsed, members, open_idx, close_idx
        raise ValueError("expected comma or closing brace")


def indent_of(text: str, pos: int) -> str:
    nl = text.rfind("\n", 0, pos)
    if nl == -1:
        return "  "
    line_prefix = text[nl + 1 : pos]
    return line_prefix if line_prefix.strip() == "" else "  "


def format_value(val, base_indent: str, multiline: bool) -> str:
    if not multiline:
        return json.dumps(val, separators=(", ", ": "))
    raw = json.dumps(val, indent=2)
    if not base_indent:
        return raw
    lines = raw.split("\n")
    return "\n".join([lines[0]] + [base_indent + ln for ln in lines[1:]])


def patch_json_object(text: str, updates: dict) -> str:
    """Raw-slice patch only the keys in `updates`, preserving every other key byte-identical."""
    cur = text
    for k, v in updates.items():
        _, members, open_idx, close_idx = parse_top_level_object(cur)
        multiline = "\n" in cur[open_idx:close_idx]
        found = next((m for m in members if m["key"] == k), None)
        if found is not None:
            ind = indent_of(cur, found["key_start"])
            val_str = format_value(v, ind, multiline)
            cur = cur[: found["val_start"]] + val_str + cur[found["val_end"] :]
        elif not members:
            val_str = format_value(v, "  ", True)
            cur = cur[: open_idx + 1] + f'\n  {json.dumps(k)}: {val_str}\n' + cur[close_idx:]
        else:
            last = members[-1]
            tail_ws = cur[last["val_end"] : close_idx]
            if multiline:
                ind = indent_of(cur, last["key_start"])
                val_str = format_value(v, ind, True)
                ins = f",\n{ind}{json.dumps(k)}: {val_str}"
            else:
                val_str = format_value(v, "", False)
                ins = f", {json.dumps(k)}: {val_str}"
            cur = cur[: last["val_end"]] + ins + tail_ws + cur[close_idx:]
    return cur


def remove_json_key(text: str, key: str, restore_tail_ws: str) -> str:
    """Remove top-level `key` and restore `restore_tail_ws` before closing brace."""
    _, members, open_idx, close_idx = parse_top_level_object(text)
    idx = next((n for n, m in enumerate(members) if m["key"] == key), None)
    if idx is None:
        return text
    m = members[idx]
    if len(members) == 1:
        return text[: open_idx + 1] + restore_tail_ws + text[close_idx:]
    if m["comma_before"] is not None and m["comma_after"] is None:
        return text[: m["comma_before"]] + restore_tail_ws + text[close_idx:]
    if m["comma_before"] is None and m["comma_after"] is not None:
        nxt = members[idx + 1]
        return text[: m["key_start"]] + text[nxt["key_start"] :]
    return text[: m["comma_before"]] + text[m["val_end"] :]


def is_managed_handler(event: str, h) -> bool:
    return (
        isinstance(h, dict)
        and isinstance(h.get("command"), str)
        and is_managed_claude_hook(event, h["command"])
    )


def is_managed_group(event: str, entry) -> bool:
    return (
        isinstance(entry, dict)
        and isinstance(entry.get("hooks"), list)
        and len(entry["hooks"]) > 0
        and all(is_managed_handler(event, h) for h in entry["hooks"])
    )


def claude_event_matches(event: str, existing, desired_list: list) -> bool:
    if not desired_list:
        if existing is None:
            return True
        if not isinstance(existing, list):
            return False
        for entry in existing:
            if isinstance(entry, dict) and isinstance(entry.get("hooks"), list):
                if any(is_managed_handler(event, h) for h in entry["hooks"]):
                    return False
        return True
    if not isinstance(existing, list):
        return False
    managed_groups = []
    for entry in existing:
        if is_managed_group(event, entry):
            managed_groups.append(entry)
        elif isinstance(entry, dict) and isinstance(entry.get("hooks"), list):
            if any(is_managed_handler(event, h) for h in entry["hooks"]):
                return False
    return managed_groups == desired_list


def merge_claude_event(event: str, existing, desired_list: list) -> list:
    if not isinstance(existing, list):
        return list(desired_list)
    out = []
    inserted = False
    for entry in existing:
        if is_managed_group(event, entry):
            if desired_list and not inserted:
                out.extend(desired_list)
                inserted = True
            continue
        if isinstance(entry, dict) and isinstance(entry.get("hooks"), list):
            if any(is_managed_handler(event, h) for h in entry["hooks"]):
                kept = [h for h in entry["hooks"] if not is_managed_handler(event, h)]
                if kept:
                    copy = dict(entry)
                    copy["hooks"] = kept
                    out.append(copy)
                continue
        out.append(entry)
    if desired_list and not inserted:
        out.extend(desired_list)
    return out


def claude_hooks_match(parsed: dict, claude_desired: dict) -> bool:
    hooks = parsed.get("hooks")
    if not isinstance(hooks, dict):
        return False
    all_events = set(claude_desired.keys()) | set(MANAGED_CLAUDE_EVENTS)
    for ev in all_events:
        want = claude_desired.get(ev, [])
        if not claude_event_matches(ev, hooks.get(ev), want):
            return False
    return True


def agy_hooks_match(parsed: dict, agy_desired: dict) -> bool:
    return all(parsed.get(k) == v for k, v in agy_desired.items())


def load_desired(hooks_dir: str):
    agy_path = os.path.join(hooks_dir, "agy.json")
    claude_path = os.path.join(hooks_dir, "claude.json")
    with open(agy_path, "r", encoding="utf-8") as fh:
        agy_desired = strict_loads(fh.read())
    with open(claude_path, "r", encoding="utf-8") as fh:
        claude_desired = strict_loads(fh.read())
    if not isinstance(agy_desired, dict) or not agy_desired:
        raise ValueError("deploy/hooks/agy.json must be a non-empty JSON object")
    if not isinstance(claude_desired, dict) or not claude_desired:
        raise ValueError("deploy/hooks/claude.json must be a non-empty JSON object")
    return agy_desired, claude_desired


def atomic_write(path: str, data: bytes, mode: int):
    parent = os.path.dirname(path)
    if parent:
        os.makedirs(parent, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=".hooks-tmp-", dir=parent or ".")
    try:
        os.fchmod(fd, mode)
        with os.fdopen(fd, "wb") as fh:
            fh.write(data)
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp, path)
    except Exception:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def validate_target_path(path: str):
    if not path.startswith("/") or "\n" in path or "\r" in path or "\0" in path:
        raise ValueError(f"invalid target path: {path}")
    if ".." in path.split("/"):
        raise ValueError(f"invalid target path: {path}")


def refuse_exit(msg: str):
    sys.stderr.write(f"refuse: {msg}\n")
    sys.exit(2)


def cmd_backup(hooks_dir: str, backup_file: str, specs: list):
    try:
        load_desired(hooks_dir)
    except Exception as e:
        refuse_exit(f"invalid deploy/hooks source: {e}")

    entries = []
    for spec in specs:
        if ":" not in spec:
            refuse_exit(f"invalid hook target spec: {spec}")
        kind, path = spec.split(":", 1)
        if kind not in ("agy", "claude"):
            refuse_exit(f"unknown hook target kind: {kind}")
        try:
            validate_target_path(path)
        except ValueError as e:
            refuse_exit(str(e))
        if os.path.lexists(path):
            st = os.stat(path)
            if not stat.S_ISREG(st.st_mode):
                refuse_exit(f"hook target is not a regular file: {path}")
            mode = stat.S_IMODE(st.st_mode)
            try:
                raw = open(path, "rb").read()
                text = raw.decode("utf-8")
                parsed, members, open_idx, close_idx = parse_top_level_object(text)
            except Exception:
                refuse_exit(f"hook target is not a valid JSON object: {path}")
            if kind == "agy":
                entries.append({
                    "kind": "agy",
                    "path": path,
                    "existed": True,
                    "mode": mode,
                    "sha256": sha256_bytes(raw),
                    "bytes_b64": base64.b64encode(raw).decode("ascii"),
                })
            else:
                hooks_m = next((m for m in members if m["key"] == "hooks"), None)
                if hooks_m is not None:
                    hooks_raw = text[hooks_m["val_start"] : hooks_m["val_end"]]
                    if not isinstance(parsed.get("hooks"), dict):
                        refuse_exit(f"claude settings hooks key is not a JSON object: {path}")
                    entries.append({
                        "kind": "claude",
                        "path": path,
                        "existed": True,
                        "mode": mode,
                        "had_hooks": True,
                        "hooks_raw": hooks_raw,
                        "hooks_sha256": sha256_bytes(hooks_raw.encode("utf-8")),
                    })
                else:
                    if members:
                        tail_ws = text[members[-1]["val_end"] : close_idx]
                    else:
                        tail_ws = text[open_idx + 1 : close_idx]
                    if tail_ws.strip() != "":
                        refuse_exit(f"unexpected non-whitespace tail in {path}")
                    entries.append({
                        "kind": "claude",
                        "path": path,
                        "existed": True,
                        "mode": mode,
                        "had_hooks": False,
                        "tail_ws": tail_ws,
                    })
        else:
            entries.append({"kind": kind, "path": path, "existed": False})

    payload = (json.dumps({"version": 1, "targets": entries}, indent=2) + "\n").encode("utf-8")
    digest = sha256_bytes(payload)
    atomic_write(backup_file, payload, 0o600)
    sha_line = f"{digest}  {os.path.basename(backup_file)}\n".encode("utf-8")
    atomic_write(backup_file + ".sha256", sha_line, 0o600)

    read_payload = open(backup_file, "rb").read()
    if sha256_bytes(read_payload) != digest:
        refuse_exit("the hooks kept copy cannot be read back")
    read_sha = open(backup_file + ".sha256", "rb").read()
    if read_sha != sha_line:
        refuse_exit("the hooks kept copy checksum cannot be read back")
    back = json.loads(read_payload.decode("utf-8"))
    if len(back.get("targets", [])) != len(entries):
        refuse_exit("the hooks kept copy target count differs on read-back")
    for orig, kept in zip(entries, back["targets"]):
        if orig != kept:
            refuse_exit(f"the hooks kept copy differs on read-back for {orig['path']}")


def cmd_apply(hooks_dir: str, backup_file: str):
    agy_desired, claude_desired = load_desired(hooks_dir)
    manifest = json.loads(open(backup_file, "r", encoding="utf-8").read())
    changed_any = False

    for entry in manifest["targets"]:
        kind = entry["kind"]
        path = entry["path"]
        if kind == "agy":
            if os.path.lexists(path):
                st = os.stat(path)
                mode = stat.S_IMODE(st.st_mode)
                text = open(path, "r", encoding="utf-8").read()
                parsed, _, _, _ = parse_top_level_object(text)
                if agy_hooks_match(parsed, agy_desired):
                    continue
                new_text = patch_json_object(text, agy_desired)
                atomic_write(path, new_text.encode("utf-8"), mode)
                changed_any = True
            else:
                new_text = json.dumps(agy_desired, indent=2) + "\n"
                atomic_write(path, new_text.encode("utf-8"), 0o644)
                changed_any = True
        else:
            if os.path.lexists(path):
                st = os.stat(path)
                mode = stat.S_IMODE(st.st_mode)
                text = open(path, "r", encoding="utf-8").read()
                parsed, members, _, _ = parse_top_level_object(text)
                if claude_hooks_match(parsed, claude_desired):
                    continue
                hooks_m = next((m for m in members if m["key"] == "hooks"), None)
                if hooks_m is not None:
                    hooks_raw = text[hooks_m["val_start"] : hooks_m["val_end"]]
                    hooks_parsed = parsed["hooks"]
                    event_updates = {}
                    events_to_remove = []
                    all_events = list(dict.fromkeys(list(hooks_parsed.keys()) + list(claude_desired.keys()) + list(MANAGED_CLAUDE_EVENTS)))
                    for ev in all_events:
                        if ev not in claude_desired and ev not in MANAGED_CLAUDE_EVENTS:
                            continue
                        want = claude_desired.get(ev, [])
                        if not claude_event_matches(ev, hooks_parsed.get(ev), want):
                            merged = merge_claude_event(ev, hooks_parsed.get(ev), want)
                            if not want and not merged:
                                events_to_remove.append(ev)
                            else:
                                event_updates[ev] = merged
                    new_hooks_raw = patch_json_object(hooks_raw, event_updates) if event_updates else hooks_raw
                    for ev in events_to_remove:
                        _, hmembers, hopen, hclose = parse_top_level_object(new_hooks_raw)
                        tail_ws = "\n" if ("\n" in new_hooks_raw[hopen:hclose]) else ""
                        new_hooks_raw = remove_json_key(new_hooks_raw, ev, tail_ws)
                    new_text = text[: hooks_m["val_start"]] + new_hooks_raw + text[hooks_m["val_end"] :]
                else:
                    new_text = patch_json_object(text, {"hooks": claude_desired})
                atomic_write(path, new_text.encode("utf-8"), mode)
                changed_any = True
            else:
                new_text = json.dumps({"hooks": claude_desired}, indent=2) + "\n"
                atomic_write(path, new_text.encode("utf-8"), 0o600)
                changed_any = True

    for entry in manifest["targets"]:
        kind = entry["kind"]
        path = entry["path"]
        text = open(path, "r", encoding="utf-8").read()
        parsed, _, _, _ = parse_top_level_object(text)
        ok = agy_hooks_match(parsed, agy_desired) if kind == "agy" else claude_hooks_match(parsed, claude_desired)
        if not ok:
            sys.stderr.write(f"hooks_readback_failed@{path}\n")
            sys.exit(1)

    print("written" if changed_any else "same")


def cmd_check(hooks_dir: str, specs: list):
    agy_desired, claude_desired = load_desired(hooks_dir)
    drifted = False
    for spec in specs:
        kind, path = spec.split(":", 1)
        if not os.path.isfile(path):
            print(f"differs {path} missing")
            drifted = True
            continue
        try:
            text = open(path, "r", encoding="utf-8").read()
            parsed, _, _, _ = parse_top_level_object(text)
        except Exception:
            print(f"differs {path} invalid_json")
            drifted = True
            continue
        ok = agy_hooks_match(parsed, agy_desired) if kind == "agy" else claude_hooks_match(parsed, claude_desired)
        if not ok:
            print(f"differs {path} hooks_drift")
            drifted = True
    if drifted:
        sys.exit(1)
    print("same")


def cmd_verify_backup(backup_file: str, required: bool = False):
    sha_file = backup_file + ".sha256"
    has_bk = os.path.isfile(backup_file)
    has_sha = os.path.isfile(sha_file)
    if not has_bk and not has_sha:
        if required:
            refuse_exit("hooks kept copy or .hooks.sha256 missing")
        return
    if not has_bk or not has_sha:
        refuse_exit("hooks kept copy or .hooks.sha256 missing")
    try:
        sha_lines = open(sha_file, "r", encoding="utf-8").read().splitlines()
    except Exception:
        refuse_exit("hooks kept copy checksum unreadable")
    if len(sha_lines) != 1:
        refuse_exit("the hooks checksum file names another file than the hooks kept copy")
    line = sha_lines[0]
    if not re.match(r"^[0-9a-f]{64} [ *]", line) or line[66:] != os.path.basename(backup_file):
        refuse_exit("the hooks checksum file names another file than the hooks kept copy")
    raw = open(backup_file, "rb").read()
    if sha256_bytes(raw) != line[:64]:
        refuse_exit("the hooks kept copy does not match its checksum")
    try:
        manifest = strict_loads(raw.decode("utf-8"))
    except Exception:
        refuse_exit("the hooks kept copy is malformed")
    if not isinstance(manifest, dict) or manifest.get("version") != 1 or not isinstance(manifest.get("targets"), list):
        refuse_exit("the hooks kept copy is malformed")
    for entry in manifest["targets"]:
        if not isinstance(entry, dict):
            refuse_exit("the hooks kept copy is malformed")
        kind = entry.get("kind")
        path = entry.get("path")
        existed = entry.get("existed")
        if kind not in ("agy", "claude") or not isinstance(path, str) or not isinstance(existed, bool):
            refuse_exit("the hooks kept copy is malformed")
        try:
            validate_target_path(path)
        except ValueError:
            refuse_exit(f"unexpected path in hooks kept copy: {path}")
        if not existed:
            continue
        mode = entry.get("mode")
        if not isinstance(mode, int) or mode < 0 or mode > 0o777:
            refuse_exit("the hooks kept copy is malformed")
        if kind == "agy":
            b64 = entry.get("bytes_b64")
            want_sha = entry.get("sha256")
            if not isinstance(b64, str) or not isinstance(want_sha, str):
                refuse_exit("the hooks kept copy is malformed")
            try:
                decoded = base64.b64decode(b64.encode("ascii"), validate=True)
            except Exception:
                refuse_exit("the hooks kept copy is malformed")
            if sha256_bytes(decoded) != want_sha:
                refuse_exit("the hooks kept copy entry digest mismatch")
        else:
            had_hooks = entry.get("had_hooks")
            if not isinstance(had_hooks, bool):
                refuse_exit("the hooks kept copy is malformed")
            if had_hooks:
                hraw = entry.get("hooks_raw")
                hsha = entry.get("hooks_sha256")
                if not isinstance(hraw, str) or not isinstance(hsha, str):
                    refuse_exit("the hooks kept copy is malformed")
                if sha256_bytes(hraw.encode("utf-8")) != hsha:
                    refuse_exit("the hooks kept copy entry digest mismatch")
                try:
                    hv = strict_loads(hraw)
                except Exception:
                    refuse_exit("the hooks kept copy is malformed")
                if not isinstance(hv, dict):
                    refuse_exit("the hooks kept copy is malformed")
            else:
                tws = entry.get("tail_ws")
                if not isinstance(tws, str) or tws.strip() != "":
                    refuse_exit("the hooks kept copy is malformed")


def cmd_restore(backup_file: str):
    if not os.path.isfile(backup_file):
        return
    manifest = json.loads(open(backup_file, "r", encoding="utf-8").read())
    for entry in manifest["targets"]:
        kind = entry["kind"]
        path = entry["path"]
        if not entry["existed"]:
            if os.path.lexists(path):
                os.unlink(path)
            continue
        mode = entry["mode"]
        if kind == "agy":
            raw = base64.b64decode(entry["bytes_b64"].encode("ascii"), validate=True)
            atomic_write(path, raw, mode)
            back = open(path, "rb").read()
            if sha256_bytes(back) != entry["sha256"]:
                sys.stderr.write(f"hooks_restore_failed@{path}\n")
                sys.exit(1)
        else:
            text = open(path, "r", encoding="utf-8").read()
            _, members, open_idx, close_idx = parse_top_level_object(text)
            hooks_m = next((m for m in members if m["key"] == "hooks"), None)
            if entry["had_hooks"]:
                hooks_raw = entry["hooks_raw"]
                if hooks_m is not None:
                    new_text = text[: hooks_m["val_start"]] + hooks_raw + text[hooks_m["val_end"] :]
                elif not members:
                    new_text = text[: open_idx + 1] + f'\n  "hooks": {hooks_raw}\n' + text[close_idx:]
                else:
                    last = members[-1]
                    tail_ws = text[last["val_end"] : close_idx]
                    multiline = "\n" in text[open_idx:close_idx]
                    if multiline:
                        ind = indent_of(text, last["key_start"])
                        ins = f',\n{ind}"hooks": {hooks_raw}'
                    else:
                        ins = f', "hooks": {hooks_raw}'
                    new_text = text[: last["val_end"]] + ins + tail_ws + text[close_idx:]
                atomic_write(path, new_text.encode("utf-8"), mode)
                back_text = open(path, "r", encoding="utf-8").read()
                _, back_members, _, _ = parse_top_level_object(back_text)
                back_m = next((m for m in back_members if m["key"] == "hooks"), None)
                if back_m is None:
                    sys.stderr.write(f"hooks_restore_failed@{path}\n")
                    sys.exit(1)
                back_raw = back_text[back_m["val_start"] : back_m["val_end"]]
                if sha256_bytes(back_raw.encode("utf-8")) != entry["hooks_sha256"]:
                    sys.stderr.write(f"hooks_restore_failed@{path}\n")
                    sys.exit(1)
            else:
                new_text = remove_json_key(text, "hooks", entry["tail_ws"])
                atomic_write(path, new_text.encode("utf-8"), mode)
                back_text = open(path, "r", encoding="utf-8").read()
                back_parsed, _, _, _ = parse_top_level_object(back_text)
                if "hooks" in back_parsed:
                    sys.stderr.write(f"hooks_restore_failed@{path}\n")
                    sys.exit(1)


def main():
    if len(sys.argv) < 2:
        refuse_exit("hooks_tool missing subcommand")
    cmd = sys.argv[1]
    if cmd == "backup":
        cmd_backup(sys.argv[2], sys.argv[3], sys.argv[4:])
    elif cmd == "apply":
        cmd_apply(sys.argv[2], sys.argv[3])
    elif cmd == "check":
        cmd_check(sys.argv[2], sys.argv[3:])
    elif cmd == "verify-backup":
        req = len(sys.argv) > 3 and sys.argv[3] == "--required"
        cmd_verify_backup(sys.argv[2], required=req)
    elif cmd == "restore":
        cmd_restore(sys.argv[2])
    else:
        refuse_exit(f"unknown hooks_tool subcommand: {cmd}")


if __name__ == "__main__":
    main()
PY
}

# Python helper for checksum-verified skill symlink snapshots, collision-safe restoration,
# and verbatim live readback (W11-R3-F3, W11-R4-S2, W11-R4-S3, W11-R4-S6).
symlinks_tool() {
  python3 -I -B - "$@" <<'PY'
import hashlib
import json
import os
import re
import sys
import tempfile


def sha256_bytes(b: bytes) -> str:
    return hashlib.sha256(b).hexdigest()


def refuse_exit(msg: str):
    sys.stderr.write(f"refuse: {msg}\n")
    sys.exit(2)


def validate_path(path: str):
    if not isinstance(path, str) or not path.startswith("/") or "\n" in path or "\r" in path or "\0" in path:
        raise ValueError(f"invalid symlink path: {path!r}")
    if ".." in path.split("/"):
        raise ValueError(f"invalid symlink path: {path!r}")


def atomic_write(path: str, data: bytes, mode: int = 0o600):
    parent = os.path.dirname(path)
    if parent:
        os.makedirs(parent, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=".symlinks-tmp-", dir=parent or ".")
    try:
        os.fchmod(fd, mode)
        with os.fdopen(fd, "wb") as fh:
            fh.write(data)
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp, path)
    except Exception:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def load_verified(snapshot_file: str) -> dict:
    sha_file = snapshot_file + ".sha256"
    if not os.path.isfile(snapshot_file) or not os.path.isfile(sha_file):
        refuse_exit("symlinks snapshot or .symlinks.sha256 missing")
    try:
        sha_lines = open(sha_file, "r", encoding="utf-8").read().splitlines()
    except OSError:
        refuse_exit("symlinks snapshot checksum unreadable")
    if len(sha_lines) != 1:
        refuse_exit("the symlinks checksum file names another file than the snapshot")
    line = sha_lines[0]
    if not re.match(r"^[0-9a-f]{64} [ *]", line) or line[66:] != os.path.basename(snapshot_file):
        refuse_exit("the symlinks checksum file names another file than the snapshot")
    raw = open(snapshot_file, "rb").read()
    if sha256_bytes(raw) != line[:64]:
        refuse_exit("the symlinks snapshot does not match its checksum")
    try:
        doc = json.loads(raw.decode("utf-8"))
    except Exception:
        refuse_exit("the symlinks snapshot is malformed")
    if not isinstance(doc, dict) or doc.get("version") != 1:
        refuse_exit("the symlinks snapshot has unsupported version")
    if not isinstance(doc.get("dst_skills"), str) or not isinstance(doc.get("managed_dirs"), list) or not isinstance(doc.get("entries"), list):
        refuse_exit("the symlinks snapshot is malformed")
    for entry in doc["entries"]:
        if not isinstance(entry, dict):
            refuse_exit("the symlinks snapshot is malformed")
        try:
            validate_path(entry.get("path"))
        except ValueError as e:
            refuse_exit(str(e))
        existed = entry.get("existed")
        is_symlink = entry.get("is_symlink")
        target = entry.get("target")
        if not isinstance(existed, bool) or not isinstance(is_symlink, bool):
            refuse_exit("the symlinks snapshot is malformed")
        if existed and is_symlink and (not isinstance(target, str) or not target or "\0" in target):
            refuse_exit("the symlinks snapshot is malformed")
        if (not existed or not is_symlink) and target is not None:
            refuse_exit("the symlinks snapshot is malformed")
    return doc


def cmd_backup(snapshot_file: str, dst_skills: str, args: list):
    if "--" not in args:
        refuse_exit("symlinks_tool backup missing -- separator")
    sep = args.index("--")
    skill_names = sorted({n for n in args[:sep] if n and not n.startswith(".") and n != ".system"})
    managed_dirs = [d.rstrip("/") for d in args[sep + 1 :] if d]
    dst_prefix = dst_skills.rstrip("/") + "/"
    seen = set()
    entries = []

    def add_entry(path: str):
        if path in seen:
            return
        seen.add(path)
        if os.path.lexists(path):
            if os.path.islink(path):
                entries.append({
                    "path": path,
                    "existed": True,
                    "is_symlink": True,
                    "target": os.readlink(path),
                })
            else:
                entries.append({
                    "path": path,
                    "existed": True,
                    "is_symlink": False,
                    "target": None,
                })
        else:
            entries.append({
                "path": path,
                "existed": False,
                "is_symlink": False,
                "target": None,
            })

    for mdir in managed_dirs:
        for name in skill_names:
            add_entry(os.path.join(mdir, name))
        if os.path.isdir(mdir):
            for name in sorted(os.listdir(mdir)):
                if name.startswith(".") or name == ".system":
                    continue
                full = os.path.join(mdir, name)
                if os.path.islink(full):
                    tgt = os.readlink(full)
                    # Snapshot all managed links AND all existing dangling links so Path B
                    # post-revert replay can restore even external dangling links pruned by legacy installers (W11-R4-S2).
                    if tgt.startswith(dst_prefix) or not os.path.exists(full):
                        add_entry(full)

    doc = {
        "version": 1,
        "dst_skills": dst_prefix,
        "managed_dirs": managed_dirs,
        "entries": entries,
    }
    payload = (json.dumps(doc, indent=2) + "\n").encode("utf-8")
    digest = sha256_bytes(payload)
    atomic_write(snapshot_file, payload, 0o600)
    sha_line = f"{digest}  {os.path.basename(snapshot_file)}\n".encode("utf-8")
    atomic_write(snapshot_file + ".sha256", sha_line, 0o600)
    load_verified(snapshot_file)


def cmd_verify_backup(snapshot_file: str):
    load_verified(snapshot_file)


def cmd_restore(snapshot_file: str):
    doc = load_verified(snapshot_file)
    # Preflight every target before mutating any symlink: refuse non-symlink collisions fail-closed (W11-R4-S3).
    for entry in doc["entries"]:
        path = entry["path"]
        existed = entry["existed"]
        is_symlink = entry["is_symlink"]
        if existed and not is_symlink:
            continue
        if os.path.lexists(path) and not os.path.islink(path):
            refuse_exit(f"skill_collision@{path}")
    for entry in doc["entries"]:
        path = entry["path"]
        existed = entry["existed"]
        is_symlink = entry["is_symlink"]
        target = entry["target"]
        if existed and not is_symlink:
            continue
        if existed and is_symlink:
            os.makedirs(os.path.dirname(path), exist_ok=True)
            if os.path.lexists(path):
                if os.path.islink(path) and os.readlink(path) == target:
                    continue
                os.unlink(path)
            os.symlink(target, path)
        else:
            if os.path.islink(path):
                os.unlink(path)


def cmd_verify(snapshot_file: str):
    doc = load_verified(snapshot_file)
    ok = True
    for entry in doc["entries"]:
        path = entry["path"]
        existed = entry["existed"]
        is_symlink = entry["is_symlink"]
        target = entry["target"]
        if existed and is_symlink:
            if not os.path.islink(path) or os.readlink(path) != target:
                print(f"differs {path} symlink_mismatch")
                ok = False
        elif existed and not is_symlink:
            if not os.path.lexists(path) or os.path.islink(path):
                print(f"differs {path} non_symlink_mismatch")
                ok = False
        else:
            if os.path.lexists(path):
                print(f"differs {path} unexpected_entry")
                ok = False
    if not ok:
        sys.exit(1)
    print("same")


def main():
    if len(sys.argv) < 2:
        refuse_exit("symlinks_tool missing subcommand")
    cmd = sys.argv[1]
    if cmd == "backup":
        cmd_backup(sys.argv[2], sys.argv[3], sys.argv[4:])
    elif cmd == "verify-backup":
        cmd_verify_backup(sys.argv[2])
    elif cmd == "restore":
        cmd_restore(sys.argv[2])
    elif cmd == "verify":
        cmd_verify(sys.argv[2])
    else:
        refuse_exit(f"unknown symlinks_tool subcommand: {cmd}")


if __name__ == "__main__":
    main()
PY
}

# Collect all skill names across staged/installed/retired skill lists (excluding dotfiles and .system).
collect_skill_names() {
  skill_names=()
  local p name s
  declare -A seen_sk=()
  add_sk() {
    local n=$1
    [ -n "$n" ] || return 0
    case "$n" in .*|.system) return 0 ;; esac
    [ -z "${seen_sk[$n]:-}" ] || return 0
    seen_sk[$n]=1
    skill_names+=("$n")
  }
  for p in "$@"; do
    case "$p" in skills/*) add_sk "${p#skills/}" ;; esac
  done
  if [ -d "$DST/skills" ]; then
    for s in "$DST/skills"/*; do
      [ -d "$s" ] || continue
      name=$(basename -- "$s")
      add_sk "$name"
    done
  fi
}

# Pre-mutation collision check across unified managed_skill_dirs() before mutating any state.
preflight_skill_collisions() {
  local mdir name link
  for mdir in "${managed_skill_dirs[@]:-}"; do
    [ -n "$mdir" ] || continue
    for name in "${skill_names[@]:-}"; do
      [ -n "$name" ] || continue
      link="$mdir/$name"
      if there "$link" && [ ! -L "$link" ]; then
        refuse "skill_collision@$link"
      fi
    done
  done
}

# Synchronize one CLI's skills symlink directory with every skill directory under $DST/skills/:
# - skips dotfiles and .system;
# - never clobbers non-symlink dirs/files (returns non-zero on collision);
# - prunes dangling symlinks ONLY when readlink starts with "$DST/skills/".
sync_skill_dir() {
  local link_dir=$1 s name link want entry tgt
  [ -n "$link_dir" ] || return 0
  mkdir -p -- "$link_dir" || return 1
  if [ -d "$DST/skills" ]; then
    for s in "$DST/skills"/*; do
      [ -d "$s" ] || continue
      name=$(basename -- "$s")
      case "$name" in .*|.system) continue ;; esac
      link="$link_dir/$name"
      want="$DST/skills/$name"
      if [ -L "$link" ]; then
        [ "$(readlink -- "$link")" = "$want" ] || ln -sfn -- "$want" "$link" || return 1
      elif [ -e "$link" ]; then
        echo "skill_collision@$link" >&2
        return 1
      else
        ln -s -- "$want" "$link" || return 1
      fi
    done
  fi
  for entry in "$link_dir"/*; do
    [ -L "$entry" ] || continue
    name=$(basename -- "$entry")
    case "$name" in .*|.system) continue ;; esac
    if [ ! -e "$entry" ]; then
      tgt=$(readlink -- "$entry" 2>/dev/null || true)
      case "$tgt" in
        "$DST/skills/"*) rm -f -- "$entry" || return 1 ;;
      esac
    fi
  done
}

sync_skill_links() {
  local mdir
  for mdir in "${managed_skill_dirs[@]:-}"; do
    [ -n "$mdir" ] || continue
    sync_skill_dir "$mdir" || return 1
  done
}

check_skill_links() {
  local ok=1 mdir s name link want entry tgt
  for mdir in "${managed_skill_dirs[@]:-}"; do
    [ -n "$mdir" ] || continue
    if [ -d "$DST/skills" ]; then
      for s in "$DST/skills"/*; do
        [ -d "$s" ] || continue
        name=$(basename -- "$s")
        case "$name" in .*|.system) continue ;; esac
        link="$mdir/$name"
        want="$DST/skills/$name"
        if [ -L "$link" ]; then
          if [ "$(readlink -- "$link")" != "$want" ]; then
            echo "differs $link wrong_target"
            ok=0
          fi
        elif [ -e "$link" ]; then
          echo "differs $link collision_not_symlink"
          ok=0
        else
          echo "differs $link missing_symlink"
          ok=0
        fi
      done
    fi
    if [ -d "$mdir" ]; then
      for entry in "$mdir"/*; do
        [ -L "$entry" ] || continue
        name=$(basename -- "$entry")
        case "$name" in .*|.system) continue ;; esac
        if [ ! -e "$entry" ]; then
          tgt=$(readlink -- "$entry" 2>/dev/null || true)
          case "$tgt" in
            "$DST/skills/"*)
              echo "differs $entry dangling_managed_symlink"
              ok=0
              ;;
          esac
        fi
      done
    fi
  done
  [ "$ok" -eq 1 ]
}

restore_moved() {
  local p
  for p in "${placed[@]:-}"; do [ -n "$p" ] || continue; rm -rf -- "$DST/$p" 2>/dev/null || true; done
  for p in "${moved_old[@]:-}"; do
    [ -n "$p" ] || continue
    if there "$DST/.old-$stamp/$p" && ! there "$DST/$p"; then
      mv -- "$DST/.old-$stamp/$p" "$DST/$p" || echo "restore_failed@$DST/$p: its previous bytes are in $DST/.old-$stamp/$p" >&2
    fi
  done
  rmdir -- "$DST/.old-$stamp/skills" "$DST/.old-$stamp" 2>/dev/null || true
  return 0
}

swap() {
  local stage=$1 p; shift
  mkdir -p -- "$DST/.old-$stamp/skills" || return 1
  for p in "$@"; do
    if there "$DST/$p"; then mv -- "$DST/$p" "$DST/.old-$stamp/$p" || return 1; moved_old+=("$p"); fi
    there "$stage/$p" || continue
    mkdir -p -- "$(dirname -- "$DST/$p")" || return 1
    mv -- "$stage/$p" "$DST/$p" || return 1; placed+=("$p")
  done
}

owned_ok() { case "$1" in *..*|skills/|skills/*/*) return 1 ;; AGENTS.md|STANDING-RULES.md|runtime-references|skills/*) return 0 ;; esac; return 1; }
paths_of() {
  cut -c67- "$1" | awk -F/ '$1=="skills"{print "skills/"$2; next} {print $1}' | sort -u
}

# Write the content manifest of <commit> into <out_file>, reading content/SHA256SUMS when the commit
# holds it or computing the same sorted SHA-256 lines from the Git tree of <commit> (never the
# working tree).
content_manifest() {
  local commit=$1 out=$2
  python3 -I -B - "$REPO" "$commit" "$out" <<'PY'
import hashlib, subprocess, sys

repo, commit, out_path = sys.argv[1:4]

def git(*args, data=None):
    return subprocess.run(
        ["git", "-C", repo, *args],
        input=data, capture_output=True, check=False,
    )

show = git("show", f"{commit}:content/SHA256SUMS")
if show.returncode == 0:
    with open(out_path, "wb") as fh:
        fh.write(show.stdout)
    sys.exit(0)

ls = git("ls-tree", "-r", "-z", commit, "content/")
if ls.returncode != 0:
    sys.exit(1)
entries = []
for raw in ls.stdout.split(b"\0"):
    if not raw:
        continue
    try:
        meta, full = raw.decode("utf-8").split("\t", 1)
    except ValueError:
        sys.exit(1)
    parts = meta.split(" ")
    if len(parts) != 3 or not full.startswith("content/"):
        sys.exit(1)
    mode, kind, oid = parts
    rel = full[len("content/"):]
    if rel == "SHA256SUMS":
        sys.exit(1)
    if kind != "blob" or mode not in ("100644", "100755"):
        sys.exit(1)
    if not rel or rel.startswith("/") or any(ord(c) < 32 for c in rel) or any(p in ("", ".", "..") for p in rel.split("/")):
        sys.exit(1)
    base = rel.rsplit("/", 1)[-1]
    if base in ("SHA256SUMS", "README.md"):
        continue
    entries.append((rel, oid))
if not entries:
    sys.exit(1)
entries.sort(key=lambda item: item[0])
batch_in = "".join(f"{oid}\n" for _, oid in entries).encode("ascii")
cat = git("cat-file", "--batch", data=batch_in)
if cat.returncode != 0:
    sys.exit(1)
buf = cat.stdout
pos = 0
lines = []
for rel, _ in entries:
    nl = buf.find(b"\n", pos)
    if nl < 0:
        sys.exit(1)
    hdr = buf[pos:nl].split(b" ")
    if len(hdr) != 3 or hdr[1] != b"blob" or not hdr[2].isdigit():
        sys.exit(1)
    size = int(hdr[2])
    body = buf[nl + 1:nl + 1 + size]
    if len(body) != size:
        sys.exit(1)
    pos = nl + 1 + size + 1
    lines.append(f"{hashlib.sha256(body).hexdigest()}  {rel}\n")
with open(out_path, "wb") as fh:
    fh.write("".join(lines).encode("utf-8"))
PY
}

tar_has_member() {
  local listing
  listing=$(tar -tf "$1") || return
  grep -qxF -- "$2" <<< "$listing"
}

tar_contract_version() {
  local tarball=$1 raw
  if ! tar_has_member "$tarball" ".backup-contract-version"; then
    echo 1
    return 0
  fi
  raw=$(tar -xOf "$tarball" ".backup-contract-version" 2>/dev/null || true)
  raw=${raw//$'\r'/}
  raw=${raw//$'\n'/}
  if [[ "$raw" =~ ^[0-9]+$ ]]; then
    echo "$raw"
  else
    refuse "invalid .backup-contract-version in tarball"
  fi
}

owned_before_ok() {
  local tarball=$1 req=0
  local -a checksum_lines
  if tar_has_member "$tarball" ".backup-requires-owned-before"; then
    req=1
  fi
  if [ "$req" -eq 1 ]; then
    [ -f "$tarball.owned-before" ] && [ ! -L "$tarball.owned-before" ] &&
      [ -f "$tarball.owned-before.sha256" ] && [ ! -L "$tarball.owned-before.sha256" ] ||
      refuse "owned-before backup or .owned-before.sha256 missing"
  elif [ -f "$tarball.owned-before.sha256" ] || [ -L "$tarball.owned-before.sha256" ]; then
    [ -f "$tarball.owned-before" ] && [ ! -L "$tarball.owned-before" ] &&
      [ -f "$tarball.owned-before.sha256" ] && [ ! -L "$tarball.owned-before.sha256" ] ||
      refuse "owned-before backup or .owned-before.sha256 missing"
  else
    return 0
  fi
  mapfile -t checksum_lines < "$tarball.owned-before.sha256"
  local checksum=${checksum_lines[0]:-}
  [ "${#checksum_lines[@]}" -eq 1 ] && [[ "$checksum" =~ ^[[:xdigit:]]{64}\ [\ \*] ]] &&
    [ "${checksum:66}" = "$(basename -- "$tarball").owned-before" ] ||
    refuse "the owned-before checksum file names another file"
  (cd "$(dirname -- "$tarball")" && sha256sum -c --quiet "$(basename -- "$tarball").owned-before.sha256") ||
    refuse "the owned-before backup does not match its checksum"
}

kept_copy_ok() {
  local p tarball=$1 checksum listing
  local -a checksum_lines
  [ -f "$tarball" ] && [ -f "$tarball.sha256" ] && [ -f "$tarball.paths" ] || refuse "tarball, .sha256 or .paths missing"
  mapfile -t checksum_lines < "$tarball.sha256"
  checksum=${checksum_lines[0]:-}
  [ "${#checksum_lines[@]}" -eq 1 ] && [[ "$checksum" =~ ^[[:xdigit:]]{64}\ [\ \*] ]] &&
    [ "${checksum:66}" = "$(basename -- "$tarball")" ] || refuse "the checksum file names another file than the tarball"
  (cd "$(dirname -- "$tarball")" && sha256sum -c --quiet "$(basename -- "$tarball").sha256") || refuse "the tarball does not match its checksum"
  listing=$(tar -tf "$tarball") || refuse "the tarball cannot be listed"
  if grep -qEv '^(\.backup-contract-version|\.backup-requires-hooks|\.backup-requires-owned-before|AGENTS\.md|STANDING-RULES\.md|runtime-references(/.*)?|skills/[A-Za-z0-9_-]+(/.*)?)?$' <<< "$listing"; then
    refuse "the tarball lists a path that is not the installer's"
  fi
  mapfile -t paths < "$tarball.paths"
  for p in "${paths[@]}"; do owned_ok "$p" || refuse "unexpected path in .paths: $p"; done
  owned_before_ok "$tarball"
  contract_version=$(tar_contract_version "$tarball")
  if tar_has_member "$tarball" ".backup-requires-hooks"; then
    hooks_tool verify-backup "$tarball.hooks" --required
  else
    hooks_tool verify-backup "$tarball.hooks"
  fi
  if [ "$contract_version" -ge 2 ]; then
    symlinks_tool verify-backup "$tarball.symlinks"
  elif [ -f "$tarball.symlinks" ] || [ -f "$tarball.symlinks.sha256" ]; then
    symlinks_tool verify-backup "$tarball.symlinks"
  fi
}

fsync_path() {
  local target=$1
  python3 -I -B - "$target" <<'PY'
import os, sys
p = sys.argv[1]
flags = os.O_RDONLY | (getattr(os, "O_DIRECTORY", 0) if os.path.isdir(p) else 0)
fd = os.open(p, flags)
try:
    os.fsync(fd)
finally:
    os.close(fd)
PY
}

fsync_backup_bundle() {
  local tb=$1 req_owned=${2:-0} req_hooks=${3:-0} f
  local -a required=("$tb" "$tb.sha256" "$tb.paths" "$tb.symlinks" "$tb.symlinks.sha256")
  if [ "$req_owned" -eq 1 ]; then
    required+=("$tb.owned-before" "$tb.owned-before.sha256")
  fi
  if [ "$req_hooks" -eq 1 ]; then
    required+=("$tb.hooks" "$tb.hooks.sha256")
  fi
  for f in "${required[@]}"; do
    [ -f "$f" ] && [ ! -L "$f" ] || refuse "required backup bundle file missing: $f"
    fsync_path "$f" || refuse "fsync failed for $f"
  done
  fsync_path "$BK" || refuse "fsync failed for backup dir $BK"
}

prepare_backup_bundle() {
  mkdir -p -- "$DST" "$BK"; chmod 0700 "$BK"
  meta_stage=$BK/.meta-$stamp
  rm -rf -- "$meta_stage"; mkdir -p -- "$meta_stage"
  collect_hook_targets
  hooks_active=0
  if [ -d "$REPO/deploy/hooks" ] && [ "${#hook_targets[@]}" -gt 0 ]; then
    hooks_active=1
  fi
  owned_before_active=0
  if [ -f "$DST/.content-paths" ]; then
    owned_before_active=1
  fi
  printf '2\n' > "$meta_stage/.backup-contract-version"
  meta_members=(".backup-contract-version")
  if [ "$hooks_active" -eq 1 ]; then
    : > "$meta_stage/.backup-requires-hooks"
    meta_members+=(".backup-requires-hooks")
  fi
  if [ "$owned_before_active" -eq 1 ]; then
    : > "$meta_stage/.backup-requires-owned-before"
    meta_members+=(".backup-requires-owned-before")
  fi
  tarball=$BK/agents-before-$stamp.tar; have=()
  for p in "${paths[@]:-}"; do [ -n "$p" ] || continue; there "$DST/$p" && have+=("$p"); done
  if [ "${#paths[@]}" -gt 0 ]; then
    printf '%s\n' "${paths[@]}" > "$tarball.paths"
  else
    : > "$tarball.paths"
  fi
  if [ "${#have[@]}" -gt 0 ]; then
    tar -C "$DST" -cpf "$tarball" "${have[@]}" -C "$meta_stage" "${meta_members[@]}"
  else
    tar -C "$meta_stage" -cpf "$tarball" "${meta_members[@]}"
  fi
  tar -tf "$tarball" > /dev/null || refuse "the kept copy cannot be read back"
  (cd "$BK" && sha256sum "$(basename "$tarball")" > "$tarball.sha256")
  chmod 0600 -- "$tarball" "$tarball.sha256" "$tarball.paths"
  if [ "$owned_before_active" -eq 1 ]; then
    cp -p -- "$DST/.content-paths" "$tarball.owned-before" || refuse "owned-before copy failed"
    (cd "$BK" && sha256sum "$(basename -- "$tarball").owned-before" > "$tarball.owned-before.sha256") || refuse "owned-before checksum failed"
    chmod 0600 -- "$tarball.owned-before" "$tarball.owned-before.sha256"
  fi
  if [ "$hooks_active" -eq 1 ]; then
    hooks_tool backup "$REPO/deploy/hooks" "$tarball.hooks" "${hook_targets[@]}"
  fi
  symlinks_tool backup "$tarball.symlinks" "$DST/skills/" "${skill_names[@]:-}" -- "${managed_skill_dirs[@]:-}"
  fsync_backup_bundle "$tarball" "$owned_before_active" "$hooks_active"
  kept_copy_ok "$tarball"
  tarball_sha256=$(awk '{print $1}' "$tarball.sha256")
}

case "${1:-}" in
backup|--backup-only)
  [ "$#" -le 2 ] || refuse "usage: backup [<commit>]"
  SRC=$REPO/content
  meta_stage=""
  sums_file=""
  trap 'rm -rf -- "${meta_stage:-}" "${sums_file:-}"' EXIT
  if [ "$#" -eq 2 ]; then
    want=$2
    [ "$(git -C "$REPO" rev-parse HEAD)" = "$want" ] || refuse "checkout is not at $want"
    [ -z "$(git -C "$REPO" status --porcelain -- content)" ] || refuse "content/ has uncommitted changes"
    if [ -d "$REPO/deploy/hooks" ]; then
      [ -z "$(git -C "$REPO" status --porcelain -- deploy/hooks)" ] || refuse "deploy/hooks/ has uncommitted changes"
    fi
    git -C "$REPO" merge-base --is-ancestor "$want" origin/main || refuse "$want is not on origin/main"
    sums_file=$(mktemp)
    content_manifest "$want" "$sums_file" || refuse "content/ manifest unreadable for $want"
    (cd "$SRC" && sha256sum -c --quiet "$sums_file") || refuse "content/ does not match its SHA256SUMS"
    mapfile -t new < <(paths_of "$sums_file")
  else
    new=()
  fi
  prev=(); [ -f "$DST/.content-paths" ] && mapfile -t prev < "$DST/.content-paths"
  mapfile -t paths < <(printf '%s\n' "${new[@]:-}" "${prev[@]:-}" | grep . | sort -u)
  for p in "${paths[@]:-}"; do [ -n "$p" ] || continue; owned_ok "$p" || refuse "unexpected owned path: $p"; done
  collect_managed_skill_dirs
  collect_skill_names "${paths[@]:-}"
  preflight_skill_collisions
  prepare_backup_bundle
  rm -rf -- "$meta_stage" "$sums_file"; meta_stage=""; sums_file=""
  trap - EXIT
  echo "backup=$tarball"
  echo "sha256=$tarball_sha256"
  ;;
install)
  [ "$#" -eq 2 ] || refuse "usage: install <commit>"
  want=$2; SRC=$REPO/content
  stage=""; meta_stage=""; sums_file=""
  trap 'rm -rf -- "${stage:-}" "${meta_stage:-}" "${sums_file:-}"' EXIT
  [ "$(git -C "$REPO" rev-parse HEAD)" = "$want" ] || refuse "checkout is not at $want"
  [ -z "$(git -C "$REPO" status --porcelain -- content)" ] || refuse "content/ has uncommitted changes"
  if [ -d "$REPO/deploy/hooks" ]; then
    [ -z "$(git -C "$REPO" status --porcelain -- deploy/hooks)" ] || refuse "deploy/hooks/ has uncommitted changes"
  fi
  git -C "$REPO" merge-base --is-ancestor "$want" origin/main || refuse "$want is not on origin/main"
  sums_file=$(mktemp)
  content_manifest "$want" "$sums_file" || refuse "content/ manifest unreadable for $want"
  (cd "$SRC" && sha256sum -c --quiet "$sums_file") || refuse "content/ does not match its SHA256SUMS"
  mapfile -t new < <(paths_of "$sums_file")
  prev=(); [ -f "$DST/.content-paths" ] && mapfile -t prev < "$DST/.content-paths"
  mapfile -t paths < <(printf '%s\n' "${new[@]}" "${prev[@]:-}" | grep . | sort -u)
  for p in "${paths[@]}"; do owned_ok "$p" || refuse "unexpected owned path: $p"; done
  collect_managed_skill_dirs
  collect_skill_names "${paths[@]}"
  preflight_skill_collisions
  mkdir -p -- "$DST" "$BK"; chmod 0700 "$BK"
  stage=$DST/.new-$stamp; meta_stage=$BK/.meta-$stamp
  rm -rf -- "$stage" "$meta_stage"; mkdir -p -- "$stage/skills" "$meta_stage"
  for p in "${new[@]}"; do cp -a -- "$SRC/$p" "$stage/$p"; done
  (cd "$stage" && sha256sum -c --quiet "$sums_file") || refuse "the staged copy does not match"
  prepare_backup_bundle

  rollback_install() {
    symlinks_tool restore "$tarball.symlinks" || true
    if [ "$hooks_active" -eq 1 ]; then
      hooks_tool restore "$tarball.hooks" || true
    fi
    restore_moved
    if [ -f "$tarball.owned-before" ]; then
      cp -p -- "$tarball.owned-before" "$DST/.content-paths"
    else
      rm -f -- "$DST/.content-paths"
    fi
    echo "install_failed_restored@$DST: the previous files are back; kept copy $tarball" >&2
    exit 1
  }

  # Keep .old-$stamp until content, ownership manifest, hooks, and symlinks ALL pass readback (W11-R4-S3).
  if ! swap "$stage" "${paths[@]}" || ! (cd "$DST" && sha256sum -c --quiet "$sums_file") || ! printf '%s\n' "${new[@]}" > "$DST/.content-paths"; then
    rollback_install
  fi
  hooks_status=""
  if [ "$hooks_active" -eq 1 ]; then
    if ! hooks_status=$(hooks_tool apply "$REPO/deploy/hooks" "$tarball.hooks"); then
      rollback_install
    fi
  fi
  if ! sync_skill_links || ! check_skill_links; then
    rollback_install
  fi
  rm -rf -- "$DST/.old-$stamp"
  if [ "$hooks_active" -eq 1 ]; then
    echo "installed $want files=$(grep -c . "$sums_file") paths=${#paths[@]} hooks=$hooks_status backup=$tarball"
  else
    echo "installed $want files=$(grep -c . "$sums_file") paths=${#paths[@]} backup=$tarball"
  fi
  ;;
rollback)
  [ "$#" -eq 2 ] || refuse "usage: rollback <tarball>"
  tarball=$2
  kept_copy_ok "$tarball"
  cur=(); [ -f "$DST/.content-paths" ] && mapfile -t cur < "$DST/.content-paths"
  path_list=$(printf '%s\n' "${paths[@]:-}")
  for c in "${cur[@]:-}"; do
    [ -n "$c" ] || continue
    grep -qxF -- "$c" <<< "$path_list" || refuse "rollback_not_latest: the target owns $c, which this kept copy does not cover; roll back the later install first"
  done
  collect_managed_skill_dirs
  collect_skill_names "${paths[@]}"
  stage=$DST/.new-$stamp; rb_tmp=$(mktemp -d)
  rm -rf -- "$stage"; mkdir -p -- "$stage"
  trap 'rm -rf -- "$stage" "$rb_tmp"' EXIT
  tar -C "$stage" -xpf "$tarball" --exclude='.backup-contract-version' --exclude='.backup-requires-hooks' --exclude='.backup-requires-owned-before'
  # Snapshot pre-rollback state covering BOTH currently configured dirs AND every exact path/dir in $tarball.symlinks
  # using NUL-delimited JSON extraction so leading/trailing tabs or whitespace are preserved verbatim (W11-R4-S3).
  if [ -f "$tarball.symlinks" ]; then
    rb_snap_names=("${skill_names[@]:-}")
    rb_snap_dirs=("${managed_skill_dirs[@]:-}")
    rb_meta_file="$rb_tmp/rb-meta.nul"
    if ! python3 -I -B -c '
import json, os, sys
d = json.load(open(sys.argv[1], "r", encoding="utf-8"))
out = sys.stdout.buffer
for md in d.get("managed_dirs", []):
    if isinstance(md, str) and md:
        out.write(b"D" + md.encode("utf-8") + b"\0")
for e in d.get("entries", []):
    if isinstance(e, dict) and isinstance(e.get("path"), str):
        out.write(b"D" + os.path.dirname(e["path"]).encode("utf-8") + b"\0")
        out.write(b"N" + os.path.basename(e["path"]).encode("utf-8") + b"\0")
' "$tarball.symlinks" > "$rb_meta_file"; then
      refuse "symlinks_snapshot_unreadable_in_rollback"
    fi
    while IFS= read -r -d '' _item; do
      [ -n "$_item" ] || continue
      _kind=${_item:0:1}
      _val=${_item:1}
      if [ "$_kind" = "D" ]; then
        rb_snap_dirs+=("$_val")
      elif [ "$_kind" = "N" ]; then
        rb_snap_names+=("$_val")
      fi
    done < "$rb_meta_file"
    symlinks_tool backup "$rb_tmp/pre.symlinks" "$DST/skills/" "${rb_snap_names[@]:-}" -- "${rb_snap_dirs[@]:-}"
  fi
  if [ -f "$tarball.hooks" ]; then
    rb_hook_specs=()
    if ! rb_hooks_out=$(python3 -I -B -c 'import json,sys; d=json.load(open(sys.argv[1],"r",encoding="utf-8")); [print(t["kind"]+":"+t["path"]) for t in d.get("targets",[])]' "$tarball.hooks"); then
      refuse "hooks_backup_unreadable_in_rollback"
    fi
    while IFS= read -r _hs; do
      [ -n "$_hs" ] || continue
      rb_hook_specs+=("$_hs")
    done <<< "$rb_hooks_out"
    if [ "${#rb_hook_specs[@]}" -gt 0 ]; then
      hooks_tool backup "$REPO/deploy/hooks" "$rb_tmp/pre.hooks" "${rb_hook_specs[@]}" || refuse "hooks_prerollback_snapshot_failed"
    fi
  fi
  [ -f "$DST/.content-paths" ] && cp -p -- "$DST/.content-paths" "$rb_tmp/owned-before"

  rollback_revert() {
    if [ -f "$rb_tmp/pre.symlinks" ]; then
      symlinks_tool restore "$rb_tmp/pre.symlinks" || true
    fi
    if [ -f "$rb_tmp/pre.hooks" ]; then
      hooks_tool restore "$rb_tmp/pre.hooks" || true
    fi
    restore_moved
    if [ -f "$rb_tmp/owned-before" ]; then
      cp -p -- "$rb_tmp/owned-before" "$DST/.content-paths"
    else
      rm -f -- "$DST/.content-paths"
    fi
    echo "rollback_failed_restored@$DST: the target is as it was before this rollback" >&2
    exit 1
  }

  # Preflight symlink restore collisions before mutating target (W11-R4-S3).
  if [ "$contract_version" -ge 2 ] || [ -f "$tarball.symlinks" ]; then
    python3 -I -B - "$tarball.symlinks" <<'PY' || refuse "skill_collision_in_rollback_restore"
import json, os, sys
doc = json.load(open(sys.argv[1], "r", encoding="utf-8"))
for e in doc.get("entries", []):
    if e.get("existed") and not e.get("is_symlink"):
        continue
    p = e["path"]
    if os.path.lexists(p) and not os.path.islink(p):
        sys.stderr.write(f"skill_collision@{p}\n")
        sys.exit(2)
PY
  fi

  if ! swap "$stage" "${paths[@]}"; then
    rollback_revert
  fi
  if [ -f "$tarball.hooks" ]; then
    if ! hooks_tool restore "$tarball.hooks"; then
      rollback_revert
    fi
  fi
  if [ -f "$tarball.owned-before" ]; then
    cp -p -- "$tarball.owned-before" "$DST/.content-paths" || rollback_revert
  else
    rm -f -- "$DST/.content-paths" || rollback_revert
  fi
  # For Wave 11 backups (contract >= 2 or .symlinks present), restore exact snapshot WITHOUT calling sync_skill_links();
  # for historical pre-Wave-11 backups lacking .symlinks, preserve legacy sync_skill_links() (W11-R3-F3, W11-R4-S3).
  if [ "$contract_version" -ge 2 ] || [ -f "$tarball.symlinks" ]; then
    if ! symlinks_tool restore "$tarball.symlinks" || ! symlinks_tool verify "$tarball.symlinks" > /dev/null; then
      rollback_revert
    fi
  else
    if ! sync_skill_links; then
      rollback_revert
    fi
  fi
  rm -rf -- "$DST/.old-$stamp"
  echo "rolled back to $tarball"
  ;;
rollback-check)
  [ "$#" -eq 2 ] || refuse "usage: rollback-check <tarball>"
  kept_copy_ok "$2"
  ;;
restore-hooks)
  [ "$#" -eq 2 ] || refuse "usage: restore-hooks <hooks-json>"
  hooks_tool verify-backup "$2" --required
  hooks_tool restore "$2"
  ;;
restore-symlinks)
  [ "$#" -eq 2 ] || refuse "usage: restore-symlinks <symlinks-json>"
  symlinks_tool restore "$2"
  ;;
verify-symlinks)
  [ "$#" -eq 2 ] || refuse "usage: verify-symlinks <symlinks-json>"
  symlinks_tool verify "$2"
  ;;
check)
  [ "$#" -eq 1 ] || refuse "usage: check"
  sums_file=$(mktemp)
  trap 'rm -f -- "${sums_file:-}"' EXIT
  head_commit=$(git -C "$REPO" rev-parse --verify HEAD 2>/dev/null || true)
  content_ok=1
  if [ ! -d "$DST" ] || [ -z "$head_commit" ] || ! content_manifest "$head_commit" "$sums_file" || ! (cd "$DST" && sha256sum -c --quiet "$sums_file" 2>/dev/null); then
    echo "differs $DST content_drift"
    content_ok=0
  fi
  collect_hook_targets
  hooks_ok=1
  if [ -d "$REPO/deploy/hooks" ] && [ "${#hook_targets[@]}" -gt 0 ]; then
    if ! hooks_check_out=$(hooks_tool check "$REPO/deploy/hooks" "${hook_targets[@]}"); then
      printf '%s\n' "$hooks_check_out"
      hooks_ok=0
    fi
  fi
  collect_managed_skill_dirs
  links_ok=1
  if ! check_skill_links; then
    links_ok=0
  fi
  if [ "$content_ok" -eq 1 ] && [ "$hooks_ok" -eq 1 ] && [ "$links_ok" -eq 1 ]; then
    echo "same"
    exit 0
  fi
  exit 1
  ;;
*) echo "usage: $0 (install <commit>|backup [<commit>]|rollback <tarball>|rollback-check <tarball>|restore-symlinks <json>|verify-symlinks <json>|check)" >&2; exit 2 ;;
esac
