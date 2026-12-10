#!/usr/bin/env bash
# Install content/ of this repository as the shared instructions of the host, or put a kept copy back.
#   scripts/install-content.sh install <commit>    from this checkout, which must be clean at <commit> on origin/main
#   scripts/install-content.sh rollback <tarball>  a tarball this script wrote before an install
#   scripts/install-content.sh rollback-check <tarball>  every check of rollback that does not read the target;
#                                                  writes nothing; exit 0, or 2 with the line rollback prints
#   scripts/install-content.sh check               read-only read-back of content/ and every hook target's hook keys;
#                                                  prints `same` (exit 0) or `differs <path> <reason>` (exit 1)
# The file list is content/SHA256SUMS (no fixed skill list). Target ${AP_CONTENT_DST:-/root/.agents}; kept copies
# in ${AP_CONTENT_BACKUP_DIR:-/var/backups/agent-platform-content} (mode 0700; kept files mode 0600).
# Order, so that a failure never leaves a half-installed tree:
#   install : verify the checkout's checksums; copy everything to a staging directory beside the target and verify
#             it THERE; write the tarball of what will be replaced and the kept copy of hook targets and read both
#             back; only then swap path by path, moving each old path aside; verify the target; merge hook targets
#             and read them back; on any failure move the old paths back and restore the hook targets.
#   rollback: verify the tarball's checksum file (and hooks kept copy, when present) and that it lists only the
#             installer's paths, extract it to a staging directory, and only then swap and restore hook targets.
#             Nothing is removed before the replacement is on disk.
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
# Symmetric CLI skill symlink directories and hook targets: managed by default for the host's /root/.agents target,
# or explicitly via AP_CLAUDE_SKILLS_DIR / AP_GEMINI_SKILLS_DIR / AP_AGY_ACCOUNTS_DIR / AP_GEMINI_HOOKS_FILE /
# AP_CLAUDE_SETTINGS_FILES (empty disables).
if [ -z "${AP_CONTENT_DST:-}" ]; then
  CLAUDE_SKILLS=${AP_CLAUDE_SKILLS_DIR-/root/.claude/skills}
  GEMINI_SKILLS=${AP_GEMINI_SKILLS_DIR-/root/.gemini/config/skills}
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
  AGY_ACCOUNTS=${AP_AGY_ACCOUNTS_DIR-}
  GEMINI_HOOKS=${AP_GEMINI_HOOKS_FILE-}
  CLAUDE_SETTINGS=${AP_CLAUDE_SETTINGS_FILES-}
fi
CLAUDE_SKILLS=${CLAUDE_SKILLS%/}
GEMINI_SKILLS=${GEMINI_SKILLS%/}
AGY_ACCOUNTS=${AGY_ACCOUNTS%/}
refuse() { echo "refuse: $*" >&2; exit 2; }
stamp=$(date -u +%Y%m%dT%H%M%SZ)-$$
moved_old=(); placed=()
# A path is there when it exists or is a symbolic link: a relative link need not resolve where it is staged.
there() { [ -e "$1" ] || [ -L "$1" ]; }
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
# Python helper for safe raw-slice JSON merge, kept copies (mode 0600, Claude `hooks` key only),
# read-back checks, and byte-identical rollback of CLI hook files. Never prints file contents.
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

AP_REQ_RE = re.compile(r"(?:^|[\s/])ap\s+request(?:$|\s|\|\||&&|;)")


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


def is_ap_request_handler(h) -> bool:
    return (
        isinstance(h, dict)
        and isinstance(h.get("command"), str)
        and bool(AP_REQ_RE.search(h["command"]))
    )


def is_ap_request_group(entry) -> bool:
    return (
        isinstance(entry, dict)
        and isinstance(entry.get("hooks"), list)
        and len(entry["hooks"]) > 0
        and all(is_ap_request_handler(h) for h in entry["hooks"])
    )


def claude_event_matches(existing, desired_list: list) -> bool:
    if not isinstance(existing, list):
        return False
    ap_groups = []
    for entry in existing:
        if is_ap_request_group(entry):
            ap_groups.append(entry)
        elif isinstance(entry, dict) and isinstance(entry.get("hooks"), list):
            if any(is_ap_request_handler(h) for h in entry["hooks"]):
                return False
    return ap_groups == desired_list


def merge_claude_event(existing, desired_list: list) -> list:
    if not isinstance(existing, list):
        return list(desired_list)
    out = []
    inserted = False
    for entry in existing:
        if is_ap_request_group(entry):
            if not inserted:
                out.extend(desired_list)
                inserted = True
            continue
        if isinstance(entry, dict) and isinstance(entry.get("hooks"), list):
            if any(is_ap_request_handler(h) for h in entry["hooks"]):
                kept = [h for h in entry["hooks"] if not is_ap_request_handler(h)]
                if kept:
                    copy = dict(entry)
                    copy["hooks"] = kept
                    out.append(copy)
                continue
        out.append(entry)
    if not inserted:
        out.extend(desired_list)
    return out


def claude_hooks_match(parsed: dict, claude_desired: dict) -> bool:
    hooks = parsed.get("hooks")
    if not isinstance(hooks, dict):
        return False
    return all(claude_event_matches(hooks.get(ev), want) for ev, want in claude_desired.items())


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

    # Read back the kept copy and verify its checksum and every target's prior bytes before any edit.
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
                    for ev, want in claude_desired.items():
                        if not claude_event_matches(hooks_parsed.get(ev), want):
                            event_updates[ev] = merge_claude_event(hooks_parsed.get(ev), want)
                    new_hooks_raw = patch_json_object(hooks_raw, event_updates)
                    new_text = text[: hooks_m["val_start"]] + new_hooks_raw + text[hooks_m["val_end"] :]
                else:
                    new_text = patch_json_object(text, {"hooks": claude_desired})
                atomic_write(path, new_text.encode("utf-8"), mode)
                changed_any = True
            else:
                new_text = json.dumps({"hooks": claude_desired}, indent=2) + "\n"
                atomic_write(path, new_text.encode("utf-8"), 0o600)
                changed_any = True

    # Read back every target and assert hook keys match deploy/hooks/.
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


def cmd_verify_backup(backup_file: str):
    sha_file = backup_file + ".sha256"
    has_bk = os.path.isfile(backup_file)
    has_sha = os.path.isfile(sha_file)
    if not has_bk and not has_sha:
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
        cmd_verify_backup(sys.argv[2])
    elif cmd == "restore":
        cmd_restore(sys.argv[2])
    else:
        refuse_exit(f"unknown hooks_tool subcommand: {cmd}")


if __name__ == "__main__":
    main()
PY
}
# Synchronize one CLI's skills symlink directory with every skill directory under $DST/skills/:
# - creates or updates symlinks for every directory in $DST/skills/* (never clobbering non-symlink dirs/files);
# - prunes dangling symlinks (retired skills such as explain-precisely, herdr-hermes, lead-monitor);
# - preserves non-managed regular directories (e.g. synced/) and valid external symlinks.
sync_skill_dir() { local link_dir=$1 s name link want entry
  [ -n "$link_dir" ] || return 0
  mkdir -p -- "$link_dir"
  if [ -d "$DST/skills" ]; then
    for s in "$DST/skills"/*; do
      [ -d "$s" ] || continue
      name=$(basename -- "$s")
      link="$link_dir/$name"
      want="$DST/skills/$name"
      if [ -L "$link" ]; then
        [ "$(readlink -- "$link")" = "$want" ] || ln -sfn -- "$want" "$link"
      elif [ ! -e "$link" ]; then
        ln -s -- "$want" "$link"
      fi
    done
  fi
  for entry in "$link_dir"/*; do
    [ -L "$entry" ] || continue
    if [ ! -e "$entry" ]; then
      rm -f -- "$entry"
    fi
  done; }
sync_skill_links() {
  local acct sdir
  sync_skill_dir "$CLAUDE_SKILLS"
  sync_skill_dir "$GEMINI_SKILLS"
  if [ -n "$AGY_ACCOUNTS" ] && [ -d "$AGY_ACCOUNTS" ]; then
    for acct in "$AGY_ACCOUNTS"/*; do
      [ -d "$acct/.gemini/config" ] || continue
      sdir="$acct/.gemini/config/skills"
      if [ -L "$sdir" ] && [ -n "$GEMINI_SKILLS" ] && [ "$(readlink -- "$sdir")" = "$GEMINI_SKILLS" ]; then
        continue
      fi
      sync_skill_dir "$sdir"
    done
  fi
}
# Put back what a failed swap changed: remove what was newly placed, then move back what was moved aside.
restore_moved() { local p
  for p in "${placed[@]:-}"; do [ -n "$p" ] || continue; rm -rf -- "$DST/$p" 2>/dev/null || true; done
  for p in "${moved_old[@]:-}"; do
    [ -n "$p" ] || continue
    if there "$DST/.old-$stamp/$p" && ! there "$DST/$p"; then
      mv -- "$DST/.old-$stamp/$p" "$DST/$p" || echo "restore_failed@$DST/$p: its previous bytes are in $DST/.old-$stamp/$p" >&2
    fi
  done
  rmdir -- "$DST/.old-$stamp/skills" "$DST/.old-$stamp" 2>/dev/null || true
  return 0; }
# swap <staging root> <relative path>...: after it, each path is what the staging root holds; a path the staging
# root does not hold is moved aside (gone from the target). A path enters a list only after its move succeeded.
swap() { local stage=$1 p; shift
  mkdir -p -- "$DST/.old-$stamp/skills" || return 1
  for p in "$@"; do
    if there "$DST/$p"; then mv -- "$DST/$p" "$DST/.old-$stamp/$p" || return 1; moved_old+=("$p"); fi
    there "$stage/$p" || continue
    mkdir -p -- "$(dirname -- "$DST/$p")" || return 1
    mv -- "$stage/$p" "$DST/$p" || return 1; placed+=("$p")
  done; }
owned_ok() { case "$1" in *..*|skills/|skills/*/*) return 1 ;; AGENTS.md|runtime-references|skills/*) return 0 ;; esac; return 1; }
paths_of() { # <SHA256SUMS> -> the top paths it owns: AGENTS.md, runtime-references, skills/<name>
  cut -c67- "$1" | awk -F/ '$1=="skills"{print "skills/"$2; next} {print $1}' | sort -u; }
# The checks of a rollback that do not read the target (rollback-check runs these and nothing else); it sets paths.
kept_copy_ok() { local p tarball=$1 checksum
  local -a checksum_lines
  [ -f "$tarball" ] && [ -f "$tarball.sha256" ] && [ -f "$tarball.paths" ] || refuse "tarball, .sha256 or .paths missing"
  mapfile -t checksum_lines < "$tarball.sha256"
  checksum=${checksum_lines[0]:-}
  [ "${#checksum_lines[@]}" -eq 1 ] && [[ "$checksum" =~ ^[[:xdigit:]]{64}\ [\ \*] ]] &&
    [ "${checksum:66}" = "$(basename -- "$tarball")" ] || refuse "the checksum file names another file than the tarball"
  (cd "$(dirname -- "$tarball")" && sha256sum -c --quiet "$(basename -- "$tarball").sha256") || refuse "the tarball does not match its checksum"
  if tar -tf "$tarball" | grep -Ev '^(AGENTS\.md|runtime-references(/.*)?|skills/[A-Za-z0-9_-]+(/.*)?)$' | grep -q .; then refuse "the tarball lists a path that is not the installer's"; fi
  mapfile -t paths < "$tarball.paths"
  for p in "${paths[@]}"; do owned_ok "$p" || refuse "unexpected path in .paths: $p"; done
  hooks_tool verify-backup "$tarball.hooks"; }
case "${1:-}" in
install)
  [ "$#" -eq 2 ] || refuse "usage: install <commit>"
  want=$2; SRC=$REPO/content
  [ "$(git -C "$REPO" rev-parse HEAD)" = "$want" ] || refuse "checkout is not at $want"
  [ -z "$(git -C "$REPO" status --porcelain -- content)" ] || refuse "content/ has uncommitted changes"
  if [ -d "$REPO/deploy/hooks" ]; then
    [ -z "$(git -C "$REPO" status --porcelain -- deploy/hooks)" ] || refuse "deploy/hooks/ has uncommitted changes"
  fi
  git -C "$REPO" merge-base --is-ancestor "$want" origin/main || refuse "$want is not on origin/main"
  (cd "$SRC" && sha256sum -c --quiet SHA256SUMS) || refuse "content/ does not match its SHA256SUMS"
  mapfile -t new < <(paths_of "$SRC/SHA256SUMS")
  # Paths the previous install owned and this content no longer names are removed too (a retired skill);
  # a skill directory this installer never installed is not touched.
  prev=(); [ -f "$DST/.content-paths" ] && mapfile -t prev < "$DST/.content-paths"
  mapfile -t paths < <(printf '%s\n' "${new[@]}" "${prev[@]:-}" | grep . | sort -u)
  for p in "${paths[@]}"; do owned_ok "$p" || refuse "unexpected owned path: $p"; done
  mkdir -p -- "$DST" "$BK"; chmod 0700 "$BK"
  stage=$DST/.new-$stamp; rm -rf -- "$stage"; mkdir -p -- "$stage/skills"
  trap 'rm -rf -- "$stage"' EXIT
  for p in "${new[@]}"; do cp -a -- "$SRC/$p" "$stage/$p"; done
  (cd "$stage" && sha256sum -c --quiet "$SRC/SHA256SUMS") || refuse "the staged copy does not match"
  tarball=$BK/agents-before-$stamp.tar; have=()
  for p in "${paths[@]}"; do there "$DST/$p" && have+=("$p"); done
  printf '%s\n' "${paths[@]}" > "$tarball.paths"
  tar -C "$DST" -cpf "$tarball" --files-from=/dev/null "${have[@]}"
  tar -tf "$tarball" > /dev/null || refuse "the kept copy cannot be read back"
  (cd "$BK" && sha256sum "$(basename "$tarball")" > "$tarball.sha256")
  chmod 0600 -- "$tarball" "$tarball.sha256" "$tarball.paths"
  [ -f "$DST/.content-paths" ] && { cp -p -- "$DST/.content-paths" "$tarball.owned-before"; chmod 0600 -- "$tarball.owned-before"; }
  collect_hook_targets
  hooks_active=0
  if [ -d "$REPO/deploy/hooks" ] && [ "${#hook_targets[@]}" -gt 0 ]; then
    hooks_tool backup "$REPO/deploy/hooks" "$tarball.hooks" "${hook_targets[@]}"
    hooks_active=1
  fi
  if ! swap "$stage" "${paths[@]}" || ! (cd "$DST" && sha256sum -c --quiet "$SRC/SHA256SUMS") || ! printf '%s\n' "${new[@]}" > "$DST/.content-paths"; then
    restore_moved
    echo "install_failed_restored@$DST: the previous files are back; kept copy $tarball" >&2; exit 1
  fi
  hooks_status=""
  if [ "$hooks_active" -eq 1 ]; then
    if ! hooks_status=$(hooks_tool apply "$REPO/deploy/hooks" "$tarball.hooks"); then
      hooks_tool restore "$tarball.hooks" || true
      restore_moved
      if [ -f "$tarball.owned-before" ]; then cp -p -- "$tarball.owned-before" "$DST/.content-paths"; else rm -f -- "$DST/.content-paths"; fi
      echo "install_failed_restored@$DST: the previous files are back; kept copy $tarball" >&2; exit 1
    fi
  fi
  rm -rf -- "$DST/.old-$stamp"
  sync_skill_links
  if [ "$hooks_active" -eq 1 ]; then
    echo "installed $want files=$(grep -c . "$SRC/SHA256SUMS") paths=${#paths[@]} hooks=$hooks_status backup=$tarball"
  else
    echo "installed $want files=$(grep -c . "$SRC/SHA256SUMS") paths=${#paths[@]} backup=$tarball"
  fi
  ;;
rollback)
  [ "$#" -eq 2 ] || refuse "usage: rollback <tarball>"
  tarball=$2
  kept_copy_ok "$tarball"
  # Only the kept copy of the LATEST install can be rolled back: a path the target owns now and this copy
  # does not cover came from a later install, which is rolled back first.
  cur=(); [ -f "$DST/.content-paths" ] && mapfile -t cur < "$DST/.content-paths"
  for c in "${cur[@]:-}"; do
    [ -n "$c" ] || continue
    printf '%s\n' "${paths[@]}" | grep -qxF -- "$c" || refuse "rollback_not_latest: the target owns $c, which this kept copy does not cover; roll back the later install first"
  done
  stage=$DST/.new-$stamp; rm -rf -- "$stage"; mkdir -p -- "$stage"
  trap 'rm -rf -- "$stage"' EXIT
  tar -C "$stage" -xpf "$tarball"
  # A path the install added (it is not in the kept copy) goes away; every other path gets its kept bytes back.
  # A failure in the middle puts the target back as it was before this rollback.
  if ! swap "$stage" "${paths[@]}"; then
    restore_moved
    echo "rollback_failed_restored@$DST: the target is as it was before this rollback" >&2; exit 1
  fi
  if [ -f "$tarball.hooks" ]; then
    if ! hooks_tool restore "$tarball.hooks"; then
      restore_moved
      echo "rollback_failed_restored@$DST: the target is as it was before this rollback" >&2; exit 1
    fi
  fi
  if [ -f "$tarball.owned-before" ]; then cp -p -- "$tarball.owned-before" "$DST/.content-paths"; else rm -f -- "$DST/.content-paths"; fi
  rm -rf -- "$DST/.old-$stamp"
  sync_skill_links
  echo "rolled back to $tarball"
  ;;
rollback-check)
  [ "$#" -eq 2 ] || refuse "usage: rollback-check <tarball>"
  kept_copy_ok "$2"
  ;;
check)
  [ "$#" -eq 1 ] || refuse "usage: check"
  SRC=$REPO/content
  content_ok=1
  if [ ! -d "$DST" ] || ! (cd "$DST" && sha256sum -c --quiet "$SRC/SHA256SUMS" 2>/dev/null); then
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
  if [ "$content_ok" -eq 1 ] && [ "$hooks_ok" -eq 1 ]; then
    echo "same"
    exit 0
  fi
  exit 1
  ;;
*) echo "usage: $0 (install <commit>|rollback <tarball>|rollback-check <tarball>|check)" >&2; exit 2 ;;
esac
