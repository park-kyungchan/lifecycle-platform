"""Tests of scripts/ap-observatory-record against specs/ap/observatory.md (R1-R21, R23-R29).

Uses only Python's standard library, synthetic data, fake child binaries (ont, herdr, systemctl,
git) first on PATH, and AP_OBSERVATORY_ROOT to isolate every host path. Never sleeps, calls the
network, or reads real host state.
"""
import copy
import datetime as dt
import errno
import fcntl
import hashlib
import importlib.machinery
import importlib.util
import io
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import threading
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_SCRIPT = REPO_ROOT / "scripts" / "ap-observatory-record"
DEFAULT_SCHEMA = REPO_ROOT / "schemas" / "observatory-record-v2.schema.json"
WINDOW_FLOOR = "2026-12-25T00:44:32Z"
READ_AT = "2026-12-26T04:00:00Z"
SOURCE_IDS = (
    "store_log",
    "store_heads",
    "panes",
    "files",
    "server",
    "pc",
    "cloud",
    "gate",
    "alerts",
)
STATIONS = (
    "request",
    "interview",
    "intent",
    "design",
    "spec",
    "order",
    "build",
    "check",
    "merge",
    "install",
    "use",
    "close",
)
NAMESPACE = {"account": "root", "instance": "vps://palantirkc"}

# Synthetic privacy sentinels (kept ASCII in source; Hangul uses Unicode escapes).
SENTINEL_SENTENCE = "synthetic secret phrase never emit"
SENTINEL_HANGUL = "\uac00\ub098\ub2e4"
SENTINEL_JAMO = "\u3131"
SENTINEL_EMAIL = "owner@example.invalid"
SENTINEL_PATH = "/private/secret/note"
SENTINEL_HEX40 = "0123456789abcdef0123456789abcdef01234567"
SENTINEL_HEX40_UPPER = "0123456789ABCDEF0123456789ABCDEF01234567"
MERGED_COMMIT_OK = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
ALL_SENTINELS = (
    SENTINEL_SENTENCE,
    SENTINEL_HANGUL,
    SENTINEL_JAMO,
    SENTINEL_EMAIL,
    SENTINEL_PATH,
    SENTINEL_HEX40,
    SENTINEL_HEX40_UPPER,
)


def script_path() -> Path:
    env_path = os.environ.get("OBSERVATORY_RECORD")
    return Path(env_path) if env_path else DEFAULT_SCRIPT


def iso(ts: dt.datetime) -> str:
    return ts.astimezone(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def parse_iso(text: str) -> dt.datetime:
    return dt.datetime.strptime(text, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=dt.timezone.utc)


def at_offset(base: str, **delta_kwargs: int) -> str:
    return iso(parse_iso(base) + dt.timedelta(**delta_kwargs))


def load_module(path: Path):
    loader = importlib.machinery.SourceFileLoader("ap_observatory_record", str(path))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    assert spec is not None
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def write_exec(path: Path, body: str) -> None:
    path.write_text(body, encoding="utf-8")
    os.chmod(path, 0o755)


def make_sources(read_at: str = READ_AT, failed: set[str] | None = None) -> list[dict]:
    failed = failed or set()
    return [
        {"id": sid, "ok": sid not in failed, "read_at": None if sid in failed else read_at}
        for sid in SOURCE_IDS
    ]


def make_host(
    *,
    server: dict | None = None,
    pc: dict | None = None,
    cloud: dict | None = None,
    gate: dict | None = None,
) -> dict:
    return {
        "server": server
        if server is not None
        else {
            "disk_free_bytes": 42_390_000_000,
            "memory_free_kb": 1024 * 1024,
            "memory_total_kb": 4096 * 1024,
            "disk_series": [{"at": READ_AT, "free_bytes": 42_390_000_000}],
        },
        "pc": pc
        if pc is not None
        else {"free_mb": 4096, "at": at_offset(READ_AT, minutes=-5), "line_mb": 2048},
        "cloud": cloud
        if cloud is not None
        else {"open_start": None, "month_seconds": 3600, "hours_line": 100},
        "gate": gate
        if gate is not None
        else {"used_pct": 42.5, "at": at_offset(READ_AT, minutes=-10), "result": "success"},
    }


def make_inputs(**overrides: object) -> dict:
    data = {
        "v": "observatory-inputs/v1",
        "read_at": READ_AT,
        "sources": make_sources(READ_AT),
        "log": [],
        "intents": [],
        "questions": [],
        "holds": [],
        "findings": [],
        "panes": [],
        "names": {},
        "files": [],
        "rounds": [],
        "specs": [],
        "host": make_host(),
    }
    data.update(overrides)
    return data


def make_log_row(
    row_id: str,
    at: str,
    action_type: str,
    *,
    outcome: str = "applied",
    session: str | None = None,
    role: str | None = None,
    keys: dict | None = None,
    p: dict | None = None,
) -> dict:
    return {
        "id": row_id,
        "at": at,
        "type": action_type,
        "outcome": outcome,
        "session": session,
        "role": role,
        "keys": keys if keys is not None else {},
        "p": p if p is not None else {},
    }


def make_intent(
    key: str,
    *,
    status: str = "confirmed",
    lead_session: str | None = None,
    directory: str | None = None,
    closed_at: str | None = None,
) -> dict:
    return {
        "key": key,
        "status": status,
        "lead_session": lead_session,
        "directory": directory,
        "closed_at": closed_at,
    }


def make_question(
    key: str,
    *,
    qclass: str = "decision",
    intent: str | None = None,
    asked_at: str = "2026-12-25T10:00:00Z",
    due_at: str | None = None,
    has_default: bool = False,
    from_session: str | None = None,
) -> dict:
    return {
        "key": key,
        "class": qclass,
        "intent": intent,
        "asked_at": asked_at,
        "due_at": due_at,
        "has_default": has_default,
        "from_session": from_session,
    }


def make_finding(
    key: str,
    *,
    detector: str = "watch_host",
    severity: str = "act",
    first_seen_at: str = "2026-12-25T05:00:00Z",
    unit: str | None = None,
) -> dict:
    return {
        "key": key,
        "detector": detector,
        "severity": severity,
        "first_seen_at": first_seen_at,
        "unit": unit,
    }


def make_pane(
    session: str,
    name: str,
    *,
    state: str = "working",
    directory: str | None = None,
) -> dict:
    return {
        "session": session,
        "name": name,
        "state": state,
        "directory": directory,
    }


def make_obj_ref(object_type: str, native_key: str) -> dict:
    return {"object_type": object_type, "namespace": NAMESPACE, "native_key": native_key}


def make_value_fields(mapping: dict) -> dict:
    return {k: {"kind": "value", "value": v} for k, v in mapping.items()}


def make_search_obj(object_type: str, native_key: str, fields: dict) -> dict:
    return {
        "id": make_obj_ref(object_type, native_key),
        "head": {"fields": make_value_fields(fields)},
    }


def make_get_obj(object_type: str, native_key: str, fields: dict) -> dict:
    return {
        "id": make_obj_ref(object_type, native_key),
        "head": 1,
        "observations": [{"change": "initial", "revision": 1, "fields": make_value_fields(fields)}],
    }


def make_herdr_agent(
    session: str,
    name: str,
    *,
    state: str = "working",
    cwd: str = "/tmp",
) -> dict:
    return {
        "agent_session": {"value": session},
        "agent_status": state,
        "cwd": cwd,
        "terminal_title": name,
        "terminal_title_stripped": name,
    }


def make_ont_log_row(
    action_id: str,
    at: str,
    action_type: str,
    *,
    outcome: str = "applied",
    session: str | None = "sess-lead-1",
    role: str | None = "lead",
    edits: list[dict] | None = None,
    parameters: dict | None = None,
    request_id: str | None = None,
    code: str | None = None,
    extra: dict | None = None,
) -> dict:
    actor = {"principal": "agent", "host": "host-a", "client": "cli"}
    if session is not None:
        actor["session"] = session
    if role is not None:
        actor["role"] = role
    row: dict = {
        "action_type": action_type,
        "domain": "work",
        "actor": actor,
        "submitted_at": at,
        "outcome": outcome,
    }
    if outcome == "applied":
        row["action_id"] = action_id
        row["edits"] = edits if edits is not None else []
    else:
        row["code"] = code or "not_granted"
        row["request_id"] = request_id or action_id
    if parameters is not None:
        row["parameters"] = parameters
    if extra:
        row.update(extra)
    return row


def make_valid_record() -> dict:
    return {
        "v": "observatory-record/v2",
        "made_at": READ_AT,
        "window": {"from": WINDOW_FLOOR, "to": READ_AT},
        "sources": make_sources(READ_AT),
        "stations": list(STATIONS),
        "leads": [
            {
                "name": "lead-alpha-1",
                "role": "lead-alpha",
                "state": "working",
                "works": [0],
                "last_at": "2026-12-25T10:00:00Z",
                "acts": 1,
            }
        ],
        "works": [
            {
                "key": "work-alpha",
                "status": "confirmed",
                "leads": [0],
                "opened_at": "2026-12-25T02:00:00Z",
                "held": False,
                "criteria": {"added": 1, "waived": 0},
                "stations": [
                    {
                        "grade": "recorded" if st == "intent" else "none",
                        "n": 1 if st == "intent" else 0,
                        "last_at": "2026-12-25T02:00:00Z" if st == "intent" else None,
                        "running": 0,
                    }
                    for st in STATIONS
                ],
                "now": {
                    "station": "intent",
                    "grade": "recorded",
                    "what": "intent_written",
                    "at": "2026-12-25T02:00:00Z",
                    "pr": None,
                    "model": None,
                },
                "waits": [0],
            }
        ],
        "events": [
            {
                "work": 0,
                "station": "intent",
                "what": "intent_written",
                "at": "2026-12-25T02:00:00Z",
                "end_at": None,
                "pr": None,
                "repo": "lifecycle-platform",
                "model": "helium",
                "verdict": None,
                "outcome": None,
                "round": None,
            }
        ],
        "events_left_out": 0,
        "waits": [
            {
                "id": "q-alpha-1",
                "work": 0,
                "lead": 0,
                "kind": "question",
                "stops": True,
                "since": "2026-12-25T03:00:00Z",
                "due_at": None,
                "round": None,
            }
        ],
        "gate": {
            "state": "open",
            "used_pct": 12.5,
            "measured_at": "2026-12-26T03:50:00Z",
            "closes_at_pct": 90,
            "service": "ok",
            "stale": False,
        },
        "hosts": {
            "server": {
                "disk_free_gb": 42.3,
                "disk_line_gb": 15,
                "memory_free_mb": 1024,
                "memory_total_mb": 4096,
                "disk_series": [{"at": READ_AT, "free_gb": 42.3}],
            },
            "pc": {
                "memory_free_mb": 4096,
                "memory_line_mb": 2048,
                "measured_at": "2026-12-26T03:55:00Z",
            },
            "cloud": {
                "on": False,
                "since": None,
                "hours_month": 1.0,
                "hours_line": 100,
            },
        },
        "alerts": {
            "server": [
                {
                    "code": "services",
                    "unit": "worker@1.service",
                    "n": 1,
                    "since": "2026-12-25T04:00:00Z",
                }
            ],
            "github": [],
            "pc": None,
            "cloud": None,
        },
        "totals": {
            "words": 0,
            "words_without_work": 0,
            "runs": 0,
            "reviews": 0,
            "merges": 0,
            "installs": 0,
            "refused": 0,
            "decisions": 0,
            "closed": 0,
        },
    }


def _keys_in_schema_order(obj: object, schema: dict, path: str = "$") -> list[str]:
    errors: list[str] = []
    if "anyOf" in schema:
        for branch in schema["anyOf"]:
            if branch.get("type") == "null" and obj is None:
                return []
            if branch.get("type") == "object" and isinstance(obj, dict):
                return _keys_in_schema_order(obj, branch, path)
            if branch.get("type") == "array" and isinstance(obj, list):
                return _keys_in_schema_order(obj, branch, path)
        return []
    if schema.get("type") == "object" and isinstance(obj, dict):
        expected = list(schema.get("properties", {}).keys())
        actual = list(obj.keys())
        filtered_expected = [k for k in expected if k in obj]
        if actual != filtered_expected:
            errors.append(f"{path}: {actual} != {filtered_expected}")
        for k, v in obj.items():
            sub = schema.get("properties", {}).get(k)
            if sub:
                errors.extend(_keys_in_schema_order(v, sub, f"{path}.{k}"))
    elif schema.get("type") == "array" and isinstance(obj, list):
        item_schema = schema.get("items")
        if item_schema:
            for i, item in enumerate(obj):
                errors.extend(_keys_in_schema_order(item, item_schema, f"{path}[{i}]"))
    return errors


def _set_at_path(root: dict, path: tuple, value: object) -> None:
    cur: object = root
    for part in path[:-1]:
        cur = cur[part]  # type: ignore[index]
    cur[path[-1]] = value  # type: ignore[index]


def _make_fake_ont_script(state_dir: Path) -> str:
    d = str(state_dir)
    return f"""#!/bin/sh
calls="{d}/ont-calls.jsonl"
cmd="$1"
body=$(cat)
[ -z "$body" ] && body="{{}}"
printf '{{"argv":["%s"],"body":%s}}\\n' "$cmd" "$body" >> "$calls"
case "$cmd" in
  log)
    outcome=applied
    case "$body" in *'"outcome":"refused"'*) outcome=refused;; esac
    if [ "$outcome" != "refused" ] && [ -e "{d}/ont-block-fifo" ]; then
      ready_p=$(cat "{d}/ont-ready-path" 2>/dev/null)
      if [ -z "$ready_p" ] || [ ! -e "$ready_p" ]; then
        [ -n "$ready_p" ] && printf 'ready\\n' > "$ready_p"
        cat "$(cat "{d}/ont-block-fifo")" > /dev/null
      fi
    fi
    if [ -e "{d}/ont-log-fail" ]; then
      echo "fake ont log failure" >&2; exit 1
    fi
    idx=0
    case "$body" in *'"continuation":"'*)
      c=${{body#*'"continuation":"'}}; c=${{c%%'"'*}}; idx=${{c##*:}}
    ;; esac
    pf="{d}/ont-log-$outcome-$idx.json"
    if [ -e "$pf" ]; then cat "$pf"
    else printf '{{"status":"ok","schema":{{"work":{{"version":62}}}},"result":{{"rows":[],"continuation":null,"withheld":0,"skipped":0,"scan_limited":false}}}}\\n'
    fi
    ;;
  search)
    ot=${{body#*'"object_type":"'}}; ot=${{ot%%'"'*}}
    if [ -e "{d}/ont-search-$ot.fail" ]; then
      echo "fake ont search failure $ot" >&2; exit 1
    fi
    pf="{d}/ont-search-$ot.json"
    if [ -e "$pf" ]; then cat "$pf"
    else printf '{{"status":"ok","schema":{{"work":{{"version":62}}}},"result":{{"objects":[],"continuation":null,"basis":{{"qualified":true}}}}}}\\n'
    fi
    ;;
  get)
    ot=${{body#*'"object_type":"'}}; ot=${{ot%%'"'*}}
    nk=${{body#*'"native_key":"'}}; nk=${{nk%%'"'*}}
    key="$ot:$nk"
    if [ -e "{d}/ont-get-$key.rc" ] || [ -e "{d}/ont-get-$key.raw" ]; then
      rc=0
      [ -e "{d}/ont-get-$key.rc" ] && rc=$(cat "{d}/ont-get-$key.rc")
      [ -e "{d}/ont-get-$key.raw" ] && cat "{d}/ont-get-$key.raw"
      exit "$rc"
    fi
    if [ -e "{d}/ont-get-fail" ] || [ -e "{d}/ont-get-$key.fail" ]; then
      echo "fake ont get failure $key" >&2; exit 1
    fi
    pf="{d}/ont-get-$key.json"
    if [ ! -e "$pf" ]; then
      printf '{{"status":"refused","code":"unavailable"}}\\n'; exit 2
    fi
    cat "$pf"
    ;;
  *)
    echo "unexpected ont verb $cmd" >&2; exit 2
    ;;
esac
"""


def _make_fake_herdr_script(state_dir: Path) -> str:
    calls = str(state_dir / "herdr-calls.jsonl")
    fail = str(state_dir / "herdr-fail")
    payload = str(state_dir / "herdr-payload.json")
    return (
        "#!/bin/sh\n"
        f'printf \'{{"argv":[\' >> "{calls}"\n'
        'sep=""\n'
        'for a in "$@"; do\n'
        f'  printf \'%s"%s"\' "$sep" "$a" >> "{calls}"\n'
        '  sep=","\n'
        'done\n'
        f'printf \']}}\\n\' >> "{calls}"\n'
        f'if [ -e "{fail}" ]; then echo "fake herdr failure" >&2; exit 1; fi\n'
        f'cat "{payload}"\n'
        'printf "\\n"\n'
    )


def _make_fake_systemctl_script(state_dir: Path) -> str:
    calls = str(state_dir / "systemctl-calls.jsonl")
    fail = str(state_dir / "systemctl-fail")
    res = str(state_dir / "systemctl-result.txt")
    lt = str(state_dir / "systemctl-last-trigger.raw")
    lt_fail = str(state_dir / "systemctl-last-trigger.fail")
    return (
        "#!/bin/sh\n"
        f'printf \'{{"argv":[\' >> "{calls}"\n'
        'sep=""; has_val=0; has_lt=0\n'
        'for a in "$@"; do\n'
        f'  printf \'%s"%s"\' "$sep" "$a" >> "{calls}"\n'
        '  sep=","; [ "$a" = "--value" ] && has_val=1; [ "$a" = "LastTriggerUSec" ] && has_lt=1\n'
        'done\n'
        f'printf \']}}\\n\' >> "{calls}"\n'
        f'if [ -e "{fail}" ]; then echo "fake systemctl failure" >&2; exit 1; fi\n'
        'if [ "$has_lt" -eq 1 ]; then\n'
        f'  if [ -e "{lt_fail}" ]; then echo "fake systemctl failure" >&2; exit 1; fi\n'
        f'  if [ -e "{lt}" ]; then cat "{lt}"; else echo "LastTriggerUSec="; fi\n'
        '  exit 0\n'
        'fi\n'
        f'if [ ! -e "{res}" ]; then echo ""; exit 0; fi\n'
        f'val=$(cat "{res}")\n'
        'if [ "$has_val" -eq 1 ]; then printf "%s\\n" "$val"; else printf "Result=%s\\n" "$val"; fi\n'
    )


def _make_fake_git_script(state_dir: Path) -> str:
    calls = str(state_dir / "git-calls.jsonl")
    fail = str(state_dir / "git-fail")
    cdir = str(state_dir / "git-commits")
    return (
        "#!/bin/sh\n"
        f'printf \'{{"argv":[\' >> "{calls}"\n'
        'sep=""; last=""; has_z=0\n'
        'for a in "$@"; do\n'
        f'  printf \'%s"%s"\' "$sep" "$a" >> "{calls}"\n'
        '  sep=","; last="$a"; [ "$a" = "-z" ] && has_z=1\n'
        'done\n'
        f'printf \']}}\\n\' >> "{calls}"\n'
        f'if [ -e "{fail}" ]; then echo "fake git failure" >&2; exit 128; fi\n'
        f'if [ -e "{cdir}/$last.fail" ]; then echo "missing commit" >&2; exit 128; fi\n'
        f'if [ "$has_z" -eq 1 ] && [ -e "{cdir}/$last.z" ]; then cat "{cdir}/$last.z"; exit 0; fi\n'
        f'if [ -e "{cdir}/$last" ]; then cat "{cdir}/$last"; exit 0; fi\n'
        'exit 128\n'
    )


class ObservatoryTestBase(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.fs_root = self.root / "host"
        self.bin = self.root / "bin"
        self.fixtures = self.root / "fixtures"
        self.state = self.root / "state"
        self.out_dir = self.root / "out"
        self.out = self.out_dir / "record.json"
        for d in (self.fs_root, self.bin, self.fixtures, self.out_dir):
            d.mkdir(parents=True, exist_ok=True)
        self.script = script_path()
        self.schema = DEFAULT_SCHEMA
        self.schema_data = json.loads(self.schema.read_text(encoding="utf-8"))

        self.env = {
            "PATH": f"{self.bin}:/usr/bin:/bin",
            "AP_OBSERVATORY_ROOT": str(self.fs_root),
            "TZ": "UTC",
        }
        self._install_default_host()
        self._install_fakes()

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def _write_host_file(self, rel: str, content: str) -> Path:
        p = self.fs_root / rel.lstrip("/")
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(content, encoding="utf-8")
        return p

    def _install_default_host(self) -> None:
        self._write_host_file(
            "proc/meminfo",
            "MemTotal:        4194304 kB\nMemFree:          512000 kB\nMemAvailable:    1048576 kB\n",
        )
        self._write_host_file(
            "var/lib/agent-platform/measure/disk.jsonl",
            json.dumps({"at": READ_AT, "fs": {"size_bytes": 100_000_000_000, "used_bytes": 57_610_000_000, "free_bytes": 42_390_000_000}}) + "\n",
        )
        self._write_host_file(
            "var/lib/agent-platform/pc-memory/windows.json",
            json.dumps({"at": at_offset(READ_AT, minutes=-5), "free_mb": 4096}) + "\n",
        )
        self._write_host_file(
            "var/lib/agent-platform/cloud-usage.json",
            json.dumps({"open_start": None, "month_seconds": 3600}) + "\n",
        )
        self._write_host_file(
            "etc/agent-platform/policy.json",
            json.dumps(
                {
                    "hosts": {
                        "pc": {"windows": {"target": "/nonexistent/target.json", "min_free_mb": 2048}},
                        "cloud": {"monthly_hours": 100},
                    }
                }
            )
            + "\n",
        )
        self._write_host_file(
            "var/lib/agent-platform/cloud-cost/watch.log",
            json.dumps({"at": at_offset(READ_AT, minutes=-10), "used_pct": 12.5, "usd": 99.99}) + "\n",
        )
        (self.fs_root / "root/workspace/work").mkdir(parents=True, exist_ok=True)
        (self.fs_root / "root/workspace/platforms/lifecycle-platform").mkdir(parents=True, exist_ok=True)

    def _install_fakes(self) -> None:
        self.set_ont_fixture({})
        self.set_herdr_fixture({"payload": {"result": {"agents": []}}})
        self.set_systemctl_fixture({"result": "success"})
        self.set_git_fixture({"commits": {}})
        write_exec(self.bin / "ont", _make_fake_ont_script(self.fixtures))
        write_exec(self.bin / "herdr", _make_fake_herdr_script(self.fixtures))
        write_exec(self.bin / "systemctl", _make_fake_systemctl_script(self.fixtures))
        write_exec(self.bin / "git", _make_fake_git_script(self.fixtures))

    def set_ont_fixture(self, data: dict) -> None:
        for p in self.fixtures.glob("ont-*"):
            if p.name != "ont-calls.jsonl":
                p.unlink(missing_ok=True)
        if data.get("log_block_fifo"):
            (self.fixtures / "ont-block-fifo").write_text(str(data["log_block_fifo"]), encoding="utf-8")
        if data.get("log_ready_file"):
            (self.fixtures / "ont-ready-path").write_text(str(data["log_ready_file"]), encoding="utf-8")
        if data.get("log_fail"):
            (self.fixtures / "ont-log-fail").write_text("1", encoding="utf-8")
        if data.get("get_fail"):
            (self.fixtures / "ont-get-fail").write_text("1", encoding="utf-8")
        for outcome in ("applied", "refused"):
            pages = data.get(f"log_{outcome}_pages")
            if pages is None:
                pages = [{"rows": data.get(f"log_{outcome}_rows", []), "continuation": None}]
            for idx, page in enumerate(pages):
                env = {
                    "status": "ok",
                    "schema": {"work": {"version": 62}},
                    "result": {
                        "rows": page["rows"],
                        "continuation": page.get("continuation"),
                        "withheld": page.get("withheld", 0),
                        "skipped": page.get("skipped", 0),
                        "scan_limited": False,
                    },
                }
                (self.fixtures / f"ont-log-{outcome}-{idx}.json").write_text(json.dumps(env) + "\n", encoding="utf-8")
        for otype in data.get("search_fail", []):
            (self.fixtures / f"ont-search-{otype}.fail").write_text("1", encoding="utf-8")
        for otype, objs in data.get("search", {}).items():
            env = {
                "status": "ok",
                "schema": {"work": {"version": 62}},
                "result": {"objects": objs, "continuation": None, "basis": {"qualified": True}},
            }
            (self.fixtures / f"ont-search-{otype}.json").write_text(json.dumps(env) + "\n", encoding="utf-8")
        for key in data.get("get_fail_keys", []):
            (self.fixtures / f"ont-get-{key}.fail").write_text("1", encoding="utf-8")
        for key, spec in data.get("get_raw", {}).items():
            (self.fixtures / f"ont-get-{key}.rc").write_text(str(spec["rc"]), encoding="utf-8")
            raw = spec.get("raw", b"")
            (self.fixtures / f"ont-get-{key}.raw").write_bytes(raw if isinstance(raw, bytes) else raw.encode("utf-8"))
        for key, obj in data.get("get", {}).items():
            if obj is None:
                continue
            env = {"status": "ok", "schema": {"work": {"version": 62}}, "result": {"objects": [obj]}}
            (self.fixtures / f"ont-get-{key}.json").write_text(json.dumps(env) + "\n", encoding="utf-8")

    def set_herdr_fixture(self, data: dict) -> None:
        fail_p = self.fixtures / "herdr-fail"
        if data.get("fail"):
            fail_p.write_text("1", encoding="utf-8")
        else:
            fail_p.unlink(missing_ok=True)
        (self.fixtures / "herdr-payload.json").write_text(
            json.dumps(data.get("payload", {"result": {"agents": []}})),
            encoding="utf-8",
        )

    def set_systemctl_fixture(self, data: dict) -> None:
        fail_p = self.fixtures / "systemctl-fail"
        res_p = self.fixtures / "systemctl-result.txt"
        lt_p = self.fixtures / "systemctl-last-trigger.raw"
        lt_fail_p = self.fixtures / "systemctl-last-trigger.fail"
        if data.get("fail"):
            fail_p.write_text("1", encoding="utf-8")
        else:
            fail_p.unlink(missing_ok=True)
        if data.get("result") is None:
            res_p.unlink(missing_ok=True)
        else:
            res_p.write_text(str(data["result"]), encoding="utf-8")
        if data.get("last_trigger_fail"):
            lt_fail_p.write_text("1", encoding="utf-8")
        else:
            lt_fail_p.unlink(missing_ok=True)
        if "last_trigger" not in data or data["last_trigger"] is None:
            lt_p.unlink(missing_ok=True)
        else:
            raw = data["last_trigger"]
            lt_p.write_bytes(raw if isinstance(raw, bytes) else raw.encode("utf-8"))

    def set_git_fixture(self, data: dict) -> None:
        fail_p = self.fixtures / "git-fail"
        if data.get("fail"):
            fail_p.write_text("1", encoding="utf-8")
        else:
            fail_p.unlink(missing_ok=True)
        cdir = self.fixtures / "git-commits"
        if cdir.exists():
            for p in cdir.iterdir():
                p.unlink()
        else:
            cdir.mkdir(parents=True, exist_ok=True)
        for commit, entry in data.get("commits", {}).items():
            if entry.get("fail"):
                (cdir / f"{commit}.fail").write_text("1", encoding="utf-8")
            else:
                lines = entry.get("files", [])
                def _git_quote(s: str) -> str:
                    raw = s.encode("utf-8")
                    if all(32 <= b < 127 and b not in (34, 92) for b in raw):
                        return s
                    return '"' + "".join(chr(b) if 32 <= b < 127 and b not in (34, 92) else f"\\{b:03o}" for b in raw) + '"'
                (cdir / commit).write_text("\n".join(_git_quote(ln) for ln in lines) + ("\n" if lines else ""), encoding="utf-8")
                (cdir / f"{commit}.z").write_bytes(b"\0".join(ln.encode("utf-8") for ln in lines) + (b"\0" if lines else b""))

    def read_calls(self, tool: str) -> list[dict]:
        p = self.fixtures / f"{tool}-calls.jsonl"
        if not p.exists():
            return []
        return [json.loads(line) for line in p.read_text(encoding="utf-8").splitlines() if line.strip()]

    def run_cli(
        self,
        args: list[str],
        *,
        env: dict | None = None,
        timeout: int = 60,
    ) -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, "-I", "-B", str(self.script), *args],
            env=self.env if env is None else env,
            capture_output=True,
            text=True,
            timeout=timeout,
        )

    def _mod(self):
        if not hasattr(self, "_loaded_mod"):
            self._loaded_mod = load_module(self.script)
        return self._loaded_mod

    def project(self, inputs: dict, *, env: dict | None = None) -> tuple[subprocess.CompletedProcess, dict]:
        if env is not None:
            inp_file = self.root / "inputs.json"
            inp_file.write_text(json.dumps(inputs), encoding="utf-8")
            res = self.run_cli(["project", "--inputs", str(inp_file)], env=env)
            self.assertEqual(res.returncode, 0, f"project failed: {res.stderr}")
            return res, json.loads(res.stdout)
        mod = self._mod()
        rec = mod.project_inputs(inputs)
        out = mod.serialize_record(rec).decode("utf-8")
        res = subprocess.CompletedProcess(["project"], 0, out, "")
        return res, rec

    def check_record(self, record: object, *, raw_bytes: bytes | None = None, schema: Path | None = None) -> subprocess.CompletedProcess:
        if schema is not None:
            rec_file = self.root / "check-record.json"
            if raw_bytes is not None:
                rec_file.write_bytes(raw_bytes)
            else:
                rec_file.write_text(json.dumps(record), encoding="utf-8")
            return self.run_cli(["check", str(rec_file), "--schema", str(schema)])
        mod = self._mod()
        raw = raw_bytes if raw_bytes is not None else json.dumps(record).encode("utf-8")
        faults = mod.check_record_bytes(raw, self.schema_data)
        if faults:
            return subprocess.CompletedProcess(["check"], 1, "", "\n".join(faults) + "\n")
        return subprocess.CompletedProcess(["check"], 0, "", "")

    def _set_mtime(self, path: Path, ts_str: str = "2026-12-25T12:00:00Z") -> None:
        ts = parse_iso(ts_str).timestamp()
        os.utime(path, (ts, ts))

    def collect(self, state: Path | None = None, now: str = READ_AT) -> tuple[subprocess.CompletedProcess, dict | None]:
        st = state or self.state
        args = ["collect", "--state", str(st)]
        if now is not None:
            args.extend(["--now", now])
        res = self.run_cli(args)
        data = json.loads(res.stdout) if res.returncode == 0 and res.stdout.strip() else None
        return res, data


class TestCliAndSafety(ObservatoryTestBase):
    # spec: specs/ap/observatory.md#R1
    def test_unknown_arguments_exit_2(self) -> None:
        res = self.run_cli(["bogus"])
        self.assertEqual(res.returncode, 2, f"stderr={res.stderr!r}")
        mod = self._mod()
        for bad in (
            [],
            ["collect"],
            ["project"],
            ["check"],
            ["run"],
            ["project", "--unknown", "x"],
            ["check", str(self.out), "--extra"],
        ):
            with redirect_stderr(io.StringIO()), redirect_stdout(io.StringIO()):
                with self.assertRaises(SystemExit) as ctx:
                    mod.main(bad)
            self.assertEqual(ctx.exception.code, 2, f"args={bad}")

    # spec: specs/ap/observatory.md#R1
    # spec: specs/ap/observatory.md#R20
    def test_check_accepts_valid_record_silently(self) -> None:
        rec = make_valid_record()
        rec_file = self.root / "valid-record.json"
        rec_file.write_text(json.dumps(rec), encoding="utf-8")
        res = self.run_cli(["check", str(rec_file)])
        self.assertEqual((res.returncode, res.stdout, res.stderr), (0, "", ""))

    # spec: specs/ap/observatory.md#R2
    def test_project_pure_same_input_twice_byte_for_byte(self) -> None:
        inputs = make_inputs(
            intents=[make_intent("work-a", lead_session="s1", directory="ws-a")],
            names={"s1": "lead-a-1"},
            panes=[make_pane("s1", "lead-a-1", state="working", directory="ws-a")],
            log=[
                make_log_row(
                    "act-1",
                    "2026-12-25T05:00:00Z",
                    "draft_intent",
                    session="s1",
                    role="lead",
                    keys={"intent": "work-a"},
                    p={"intent": "work-a"},
                )
            ],
        )
        res1, rec1 = self.project(inputs, env={"PATH": "/usr/bin:/bin", "TZ": "UTC"})
        res2, _ = self.project(
            inputs,
            env={"PATH": "", "TZ": "Asia/Seoul", "AP_OBSERVATORY_ROOT": "/nonexistent/obs"},
        )
        self.assertEqual(res1.stdout, res2.stdout)
        self.assertTrue(res1.stdout.endswith("\n"))
        self.assertFalse(res1.stdout.endswith("\n\n"))
        self.assertNotIn(" ", res1.stdout.strip())
        self.assertEqual(rec1["made_at"], inputs["read_at"])
        self.assertEqual(_keys_in_schema_order(rec1, self.schema_data), [])

    # spec: specs/ap/observatory.md#R3
    def test_run_writes_mode_0600_and_preserves_old_on_failure(self) -> None:
        self.set_ont_fixture(
            {
                "search": {
                    "intent": [make_search_obj("intent", "work-a", {"status": "confirmed", "directory": "/root/workspace/work/ws-a"})]
                }
            }
        )
        res = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(stat.S_IMODE(os.stat(self.out).st_mode), 0o600)
        self.assertEqual(list(self.out_dir.iterdir()), [self.out])
        old_bytes = self.out.read_bytes()
        chk = self.run_cli(["check", str(self.out)])
        self.assertEqual((chk.returncode, chk.stdout, chk.stderr), (0, "", ""))

        # Failure with invalid schema preserves existing <out> byte for byte.
        bad_schema = self.root / "bad-schema.json"
        bad_schema.write_text("{not json", encoding="utf-8")
        res2 = self.run_cli(
            ["run", "--state", str(self.state), "--out", str(self.out), "--schema", str(bad_schema), "--now", READ_AT]
        )
        self.assertEqual(res2.returncode, 1)
        self.assertEqual(self.out.read_bytes(), old_bytes)

        # Valid schema that refuses the finished record in check preserves existing <out> byte for byte.
        refuse_schema = copy.deepcopy(self.schema_data)
        refuse_schema["properties"]["v"]["const"] = "observatory-record/v99"
        refuse_schema_p = self.root / "refuse-schema.json"
        refuse_schema_p.write_text(json.dumps(refuse_schema), encoding="utf-8")
        res3 = self.run_cli(
            ["run", "--state", str(self.state), "--out", str(self.out), "--schema", str(refuse_schema_p), "--now", READ_AT]
        )
        self.assertEqual(res3.returncode, 1)
        self.assertRegex(res3.stderr.strip(), r"^[a-z0-9_]+@")
        self.assertEqual(self.out.read_bytes(), old_bytes)

    # spec: specs/ap/observatory.md#R1
    def test_now_invalid_exits_2_and_sets_read_at(self) -> None:
        self.assertEqual(self.run_cli(["collect", "--state", str(self.state), "--now", "not-a-time"]).returncode, 2)
        self.assertEqual(self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", "not-a-time"]).returncode, 2)
        res, inp = self.collect(now="2026-12-26T06:00:00Z")
        self.assertEqual(res.returncode, 0, res.stderr)
        assert inp is not None
        self.assertEqual(inp["read_at"], "2026-12-26T06:00:00Z")

    # spec: specs/ap/observatory.md#R3
    def test_run_flock_second_run_exits_0_without_writing(self) -> None:
        fifo_path = self.root / "release.fifo"
        ready_path = self.root / "first.ready"
        os.mkfifo(fifo_path)
        self.set_ont_fixture({"log_block_fifo": str(fifo_path), "log_ready_file": str(ready_path)})

        sentinel = b'{"old":true}\n'
        self.out.write_bytes(sentinel)
        proc1 = subprocess.Popen(
            [sys.executable, "-I", "-B", str(self.script), "run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT],
            env=self.env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        released = False
        try:
            # Wait for the fake ont log child to signal readiness before testing flock.
            deadline = dt.datetime.now(dt.timezone.utc) + dt.timedelta(seconds=30)
            waiter = threading.Event()
            while not ready_path.exists():
                if proc1.poll() is not None:
                    _, err1 = proc1.communicate(timeout=5)
                    self.fail(f"first run exited early ({proc1.returncode}): {err1}")
                if dt.datetime.now(dt.timezone.utc) >= deadline:
                    self.fail("first run did not reach ont log")
                waiter.wait(0.01)

            res2 = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT], timeout=30)
            self.assertEqual(res2.returncode, 0, res2.stderr)
            self.assertEqual(self.out.read_bytes(), sentinel)
        finally:
            if not released and proc1.poll() is None:
                try:
                    fd = os.open(fifo_path, os.O_WRONLY | os.O_NONBLOCK)
                    try:
                        os.write(fd, b"go\n")
                    finally:
                        os.close(fd)
                    released = True
                except OSError as exc:
                    if exc.errno != errno.ENXIO:
                        raise
            if proc1.poll() is None:
                try:
                    proc1.communicate(timeout=30)
                except subprocess.TimeoutExpired:
                    proc1.kill()
                    proc1.communicate(timeout=5)
            else:
                proc1.communicate(timeout=5)
        self.assertEqual(proc1.returncode, 0)

    # spec: specs/ap/observatory.md#R4
    def test_state_dir_mode_0700_and_only_allowed_child_commands(self) -> None:
        self.set_git_fixture({"commits": {MERGED_COMMIT_OK: {"files": ["specs/ap/observatory.md"]}}})
        self.set_ont_fixture(
            {
                "log_applied_rows": [
                    make_ont_log_row(
                        "m-1",
                        "2026-12-25T12:00:00Z",
                        "close_merge",
                        edits=[{"change": "update", "id": make_obj_ref("merge", "merge-1")}],
                        parameters={
                            "merge": make_obj_ref("merge", "merge-1"),
                            "outcome": "landed",
                            "merged_commit": MERGED_COMMIT_OK,
                        },
                    )
                ],
                "get": {
                    "merge:merge-1": make_get_obj(
                        "merge",
                        "merge-1",
                        {"repository": "owner/lifecycle-platform", "pull_request": 7},
                    )
                },
            }
        )
        res = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(stat.S_IMODE(os.stat(self.state).st_mode), 0o700)
        ont_calls = self.read_calls("ont")
        herdr_calls = self.read_calls("herdr")
        systemctl_calls = self.read_calls("systemctl")
        git_calls = self.read_calls("git")
        self.assertTrue(ont_calls, "ont was not called")
        self.assertTrue(herdr_calls, "herdr was not called")
        self.assertTrue(systemctl_calls, "systemctl was not called")
        self.assertTrue(git_calls, "git was not called")
        for call in ont_calls:
            self.assertIn(call["argv"][0], ("log", "search", "get"))
        for call in herdr_calls:
            self.assertEqual(call["argv"][:2], ["agent", "list"])
        for call in systemctl_calls:
            self.assertEqual(call["argv"][0], "show")
        result_calls = [c["argv"] for c in systemctl_calls if "Result" in c["argv"]]
        self.assertEqual(result_calls, [["show", "-p", "Result", "ap-cloud-cost.service"]])
        self.assertTrue((REPO_ROOT / "deploy" / result_calls[0][-1]).is_file())
        for call in git_calls:
            self.assertEqual(call["argv"][0], "-C")
            self.assertIn("diff", call["argv"])
            self.assertIn("--name-only", call["argv"])

    # spec: specs/ap/observatory.md#R20
    def _assert_check_refuses_pairs(self, pairs: list[tuple[tuple, str]]) -> None:
        for path, val in pairs:
            rec = make_valid_record()
            _set_at_path(rec, path, val)
            res = self.check_record(rec)
            self.assertEqual(res.returncode, 1, f"expected refusal for {val!r} at {path}")
            lines = [ln for ln in res.stderr.splitlines() if ln]
            self.assertTrue(lines, f"missing fault line for {val!r} at {path}")
            for ln in lines:
                self.assertRegex(ln, r"^[a-z0-9_]+@")

    # spec: specs/ap/observatory.md#R20
    def test_check_refuses_planted_strings_top_works_leads(self) -> None:
        self._assert_check_refuses_pairs(
            [
                (("made_at",), SENTINEL_SENTENCE),
                (("made_at",), SENTINEL_HEX40),
                (("window", "from"), SENTINEL_HANGUL),
                (("window", "from"), SENTINEL_EMAIL),
                (("works", 0, "key"), SENTINEL_SENTENCE),
                (("works", 0, "key"), SENTINEL_JAMO),
                (("works", 0, "key"), SENTINEL_PATH),
                (("works", 0, "key"), SENTINEL_HEX40_UPPER),
                (("leads", 0, "name"), SENTINEL_HANGUL),
                (("leads", 0, "name"), SENTINEL_EMAIL),
            ]
        )

    # spec: specs/ap/observatory.md#R20
    def test_check_refuses_planted_strings_events_waits_alerts(self) -> None:
        self._assert_check_refuses_pairs(
            [
                (("events", 0, "repo"), SENTINEL_SENTENCE),
                (("events", 0, "repo"), SENTINEL_HEX40),
                (("events", 0, "repo"), SENTINEL_EMAIL),
                (("waits", 0, "id"), SENTINEL_HANGUL),
                (("waits", 0, "id"), SENTINEL_JAMO),
                (("waits", 0, "id"), SENTINEL_PATH),
                (("waits", 0, "id"), SENTINEL_HEX40_UPPER),
                (("alerts", "server", 0, "unit"), SENTINEL_SENTENCE),
                (("alerts", "server", 0, "unit"), SENTINEL_HANGUL),
                (("alerts", "server", 0, "unit"), SENTINEL_PATH),
                (("alerts", "server", 0, "unit"), SENTINEL_HEX40),
            ]
        )
        # Confirm @ is accepted in alerts.server[].unit.
        ok_rec = make_valid_record()
        ok_rec["alerts"]["server"][0]["unit"] = "worker@2.service"
        res_ok = self.check_record(ok_rec)
        self.assertEqual((res_ok.returncode, res_ok.stdout, res_ok.stderr), (0, "", ""))

    # spec: specs/ap/observatory.md#R20
    def test_check_refuses_oversized_file_and_schema_faults(self) -> None:
        rec = make_valid_record()
        padded = json.dumps(rec) + (" " * 400_005) + "\n"
        res = self.check_record(None, raw_bytes=padded.encode("utf-8"))
        self.assertEqual(res.returncode, 1)
        self.assertTrue(res.stderr.strip())

        bad_v = copy.deepcopy(rec)
        bad_v["v"] = "observatory-record/v1"
        self.assertEqual(self.check_record(bad_v).returncode, 1)

        extra = copy.deepcopy(rec)
        extra["unexpected"] = "ok"
        self.assertEqual(self.check_record(extra).returncode, 1)

        missing = copy.deepcopy(rec)
        del missing["totals"]
        self.assertEqual(self.check_record(missing).returncode, 1)


class TestCollectAndPrivacy(ObservatoryTestBase):
    # spec: specs/ap/observatory.md#R5
    def test_collect_inputs_shape_and_source_order(self) -> None:
        self.set_ont_fixture(
            {
                "log_applied_rows": [
                    make_ont_log_row(
                        "a-1",
                        "2026-12-25T10:00:00Z",
                        "draft_intent",
                        session="11111111-2222-3333-4444-555555555555",
                        edits=[
                            {"change": "update", "id": make_obj_ref("intent", "wrong-mod")},
                            {"change": "initial", "id": make_obj_ref("intent", "work-a")},
                        ],
                        parameters={"intent": make_obj_ref("intent", "work-a")},
                    ),
                    make_ont_log_row(
                        "a-2",
                        "2026-12-25T11:00:00Z",
                        "amend_intent",
                        session="11111111-2222-3333-4444-555555555555",
                        edits=[{"change": "update", "id": make_obj_ref("intent", "work-a")}],
                        parameters={"intent": make_obj_ref("intent", "work-a")},
                    ),
                    make_ont_log_row(
                        "a-3",
                        "2026-12-25T11:05:00Z",
                        "record_session",
                        session="11111111-2222-3333-4444-555555555555",
                        role="other",
                        parameters={
                            "intent": make_obj_ref("intent", "work-a"),
                            "role": "alpha, beta-gamma delta",
                            "model": "opus",
                            "started_at": "2026-12-25T10:30:00Z",
                            "ended_at": "2026-12-25T11:00:00Z",
                        },
                    ),
                    make_ont_log_row(
                        "a-4",
                        "2026-12-25T11:10:00Z",
                        "request_merge",
                        session="11111111-2222-3333-4444-555555555555",
                        edits=[{"change": "initial", "id": make_obj_ref("merge", "m-real")}],
                        parameters={
                            "intent": make_obj_ref("intent", "work-a"),
                            "repository": "org-one/life-plat",
                            "pull_request": 12,
                        },
                    ),
                ],
                "log_refused_rows": [
                    make_ont_log_row(
                        "rq-ab-1T2-cd",
                        "2026-12-25T11:15:00Z",
                        "draft_intent",
                        outcome="refused",
                        request_id="rq-ab-1T2-cd",
                    )
                ],
                "search": {
                    "intent": [
                        make_search_obj("intent", "work-a", {"status": "confirmed", "directory": "/root/workspace/work/ws-alpha"}),
                        make_search_obj("intent", "work-b", {"status": "draft", "directory": "/root/workspace/work/ws-beta/sub"}),
                    ],
                    "question": [
                        make_search_obj(
                            "question",
                            "q-shape-1",
                            {
                                "state": "open",
                                "to": "user",
                                "class": "decision",
                                "intent": make_obj_ref("intent", "work-a"),
                                "asked_at": "2026-12-25T09:00:00Z",
                                "from": "A1 2b",
                            },
                        )
                    ],
                    "finding": [
                        make_search_obj(
                            "finding",
                            "watch-services-1",
                            {
                                "detector": "watch:host",
                                "severity": "urgent",
                                "state": "open",
                                "first_seen_at": "2026-12-25T05:00:00Z",
                                "summary": "failed alpha.service",
                            },
                        ),
                        make_search_obj(
                            "finding",
                            "watch-bypass-1",
                            {
                                "detector": "watch:bypass-audit",
                                "severity": "act",
                                "state": "open",
                                "first_seen_at": "2026-12-25T05:01:00Z",
                                "summary": "",
                            },
                        ),
                        make_search_obj(
                            "finding",
                            "watch-storage-1",
                            {
                                "detector": "watch:disk-free-low",
                                "severity": "act",
                                "state": "open",
                                "first_seen_at": "2026-12-25T05:02:00Z",
                                "summary": "",
                            },
                        ),
                        make_search_obj(
                            "finding",
                            "watch-host-1",
                            {
                                "detector": "watch check host-load",
                                "severity": "act",
                                "state": "open",
                                "first_seen_at": "2026-12-25T05:03:00Z",
                                "summary": "",
                            },
                        ),
                        make_search_obj(
                            "finding",
                            "watch-holds-1",
                            {
                                "detector": "watch:a-b",
                                "severity": "act",
                                "state": "planned",
                                "first_seen_at": "2026-12-25T05:04:00Z",
                                "summary": "",
                            },
                        ),
                        make_search_obj(
                            "finding",
                            "watch-checks-1",
                            {
                                "detector": "watch:a-b-c",
                                "severity": "act",
                                "state": "open",
                                "first_seen_at": "2026-12-25T05:05:00Z",
                                "summary": "",
                            },
                        ),
                        make_search_obj(
                            "finding",
                            "watch-accounts-1",
                            {
                                "detector": "watch a b-c",
                                "severity": "urgent",
                                "state": "open",
                                "first_seen_at": "2026-12-25T05:06:00Z",
                                "summary": "",
                            },
                        ),
                        make_search_obj(
                            "finding",
                            "non-watch-1",
                            {
                                "detector": "Aa a1b2c3, a-b c d e",
                                "severity": "urgent",
                                "state": "open",
                                "first_seen_at": "2026-12-25T05:07:00Z",
                                "summary": "failed skip.service",
                            },
                        ),
                    ],
                },
            }
        )
        self.set_herdr_fixture(
            {
                "payload": {
                    "result": {
                        "agents": [
                            make_herdr_agent(
                                "11111111-2222-3333-4444-555555555555",
                                "lead-alpha-1",
                                state="working",
                                cwd="/root/workspace/work/ws-alpha/wt/unit-1",
                            ),
                            make_herdr_agent(
                                "22222222-3333-4444-5555-666666666666",
                                "lead-beta-1",
                                state="weird_status",
                                cwd="/tmp/elsewhere",
                            ),
                        ]
                    }
                }
            }
        )
        res, inp = self.collect()
        self.assertEqual(res.returncode, 0, res.stderr)
        assert inp is not None
        self.assertEqual(inp["v"], "observatory-inputs/v1")
        self.assertEqual([s["id"] for s in inp["sources"]], list(SOURCE_IDS))
        self.assertTrue(all(s["ok"] for s in inp["sources"]))
        by_key = {it["key"]: it for it in inp["intents"]}
        self.assertEqual(by_key["work-a"]["directory"], "ws-alpha")
        self.assertIsNone(by_key["work-b"]["directory"])
        self.assertIsNone(inp["questions"][0]["from_session"])
        self.assertEqual(len(inp["findings"]), 7)
        for f in inp["findings"]:
            self.assertNotIn("detector", f)
        for det in (
            "watch:host",
            "watch:bypass-audit",
            "watch:disk-free-low",
            "watch check host-load",
            "watch:a-b",
            "watch:a-b-c",
            "watch a b-c",
            "Aa a1b2c3, a-b c d e",
            "rq-ab-1T2-cd",
        ):
            self.assertNotIn(det, res.stdout)
        findings_by_key = {f["key"]: f for f in inp["findings"]}
        self.assertEqual(findings_by_key["watch-services-1"]["unit"], "alpha.service")
        panes_by_s = {p["session"]: p for p in inp["panes"]}
        self.assertEqual(panes_by_s["11111111-2222-3333-4444-555555555555"]["directory"], "ws-alpha")
        self.assertEqual(panes_by_s["22222222-3333-4444-5555-666666666666"]["state"], "unknown")
        self.assertIsNone(panes_by_s["22222222-3333-4444-5555-666666666666"]["directory"])
        rows_by_id = {r["id"]: r for r in inp["log"]}
        self.assertEqual(rows_by_id["a-1"]["keys"], {"intent": "work-a"})
        self.assertEqual(rows_by_id["a-2"]["keys"], {"intent": "work-a"})
        self.assertEqual(rows_by_id["a-3"]["p"]["role"], "other")
        self.assertEqual(rows_by_id["a-4"]["p"]["repository"], "org-one/life-plat")
        ref_id = hashlib.sha256(b"rq-ab-1T2-cd").hexdigest()[:32]
        self.assertEqual(rows_by_id[ref_id]["outcome"], "refused")
        _, rec = self.project(inp)
        alert_total = sum(e["n"] for e in rec["alerts"]["server"]) + sum(e["n"] for e in rec["alerts"]["github"])
        self.assertEqual(alert_total, 7)
        for p in self.state.rglob("*"):
            if p.is_file():
                body = p.read_text(encoding="utf-8", errors="ignore")
                self.assertNotIn("watch:bypass-audit", body)
                self.assertNotIn("rq-ab-1T2-cd", body)
        rec_text = json.dumps(rec)
        self.assertNotIn("watch:bypass-audit", rec_text)
        self.assertNotIn("rq-ab-1T2-cd", rec_text)

    # spec: specs/ap/observatory.md#R6
    def test_collect_incremental_overlap_dedup_and_pagination(self) -> None:
        r1 = make_ont_log_row(
            "a-1",
            "2026-12-25T10:00:00Z",
            "draft_intent",
            edits=[{"change": "initial", "id": make_obj_ref("intent", "w1")}],
            parameters={"intent": make_obj_ref("intent", "w1")},
        )
        r2 = make_ont_log_row(
            "a-2",
            "2026-12-25T12:00:00Z",
            "amend_intent",
            edits=[{"change": "update", "id": make_obj_ref("intent", "w1")}],
            parameters={"intent": make_obj_ref("intent", "w1")},
        )
        r_old = make_ont_log_row(
            "a-0",
            "2026-12-24T00:00:00Z",
            "amend_intent",
            edits=[{"change": "update", "id": make_obj_ref("intent", "w1")}],
            parameters={"intent": make_obj_ref("intent", "w1")},
        )
        self.set_ont_fixture(
            {
                "log_applied_pages": [
                    {"rows": [r2], "continuation": "p:1"},
                    {"rows": [r1, r_old], "continuation": None},
                ]
            }
        )
        res1, inp1 = self.collect()
        self.assertEqual(res1.returncode, 0, res1.stderr)
        assert inp1 is not None
        self.assertEqual([r["id"] for r in inp1["log"]], ["a-1", "a-2"])
        first_log_calls = [c for c in self.read_calls("ont") if c["argv"][0] == "log" and c["body"].get("outcome", "applied") == "applied"]
        self.assertGreaterEqual(len(first_log_calls), 2)
        self.assertEqual(first_log_calls[0]["body"].get("since"), WINDOW_FLOOR)

        # Second collect must ask since 12:00:00Z - 300s = 11:55:00Z and deduplicate a-2.
        r3 = make_ont_log_row(
            "a-3",
            "2026-12-25T12:05:00Z",
            "confirm_intent",
            edits=[{"change": "update", "id": make_obj_ref("intent", "w1")}],
            parameters={"intent": make_obj_ref("intent", "w1")},
        )
        (self.fixtures / "ont-calls.jsonl").unlink(missing_ok=True)
        self.set_ont_fixture({"log_applied_rows": [r3, r2]})
        res2, inp2 = self.collect()
        self.assertEqual(res2.returncode, 0, res2.stderr)
        assert inp2 is not None
        self.assertEqual([r["id"] for r in inp2["log"]], ["a-1", "a-2", "a-3"])
        second_log_calls = [c for c in self.read_calls("ont") if c["argv"][0] == "log" and c["body"].get("outcome", "applied") == "applied"]
        self.assertEqual(second_log_calls[0]["body"].get("since"), "2026-12-25T11:55:00Z")

    # spec: specs/ap/observatory.md#R6
    def test_collect_corrupt_state_means_first_time(self) -> None:
        self.state.mkdir(parents=True, exist_ok=True)
        (self.state / "log.json").write_text("{corrupt", encoding="utf-8")
        (self.state / "log.jsonl").write_text("{corrupt\n", encoding="utf-8")
        (self.state / "state.json").write_text("{corrupt", encoding="utf-8")
        res, inp = self.collect()
        self.assertEqual(res.returncode, 0, res.stderr)
        assert inp is not None
        self.assertEqual(inp["log"], [])

    # spec: specs/ap/observatory.md#R6
    def test_collect_enriches_missing_first_row_with_ont_get(self) -> None:
        self.set_ont_fixture(
            {
                "log_applied_rows": [
                    make_ont_log_row(
                        "c-1",
                        "2026-12-25T12:00:00Z",
                        "close_run",
                        parameters={"run": make_obj_ref("run", "run-99")},
                    ),
                    make_ont_log_row(
                        "u-1",
                        "2026-12-25T13:00:00Z",
                        "record_use",
                        parameters={"unit": make_obj_ref("unit", "unit-7")},
                    ),
                ],
                "get": {
                    "run:run-99": make_get_obj(
                        "run",
                        "run-99",
                        {"intent": make_obj_ref("intent", "w1"), "role": "implementer", "model": "opus"},
                    ),
                    "unit:unit-7": make_get_obj(
                        "unit",
                        "unit-7",
                        {"intent": make_obj_ref("intent", "w1")},
                    ),
                },
            }
        )
        res, inp = self.collect()
        self.assertEqual(res.returncode, 0, res.stderr)
        assert inp is not None
        rows = {r["id"]: r for r in inp["log"]}
        self.assertEqual(rows["c-1"]["p"].get("intent"), "w1")
        self.assertEqual(rows["c-1"]["p"].get("role"), "other")
        self.assertEqual(rows["u-1"]["p"].get("intent"), "w1")

    # spec: specs/ap/observatory.md#R7
    def test_collect_refused_unlisted_and_merged_commit_handling(self) -> None:
        self.set_git_fixture({"commits": {MERGED_COMMIT_OK: {"files": ["specs/ap/observatory.md"]}}})
        self.set_ont_fixture(
            {
                "log_applied_rows": [
                    make_ont_log_row(
                        "unlisted-lead",
                        "2026-12-25T09:00:00Z",
                        "custom_lead_op",
                        role="lead",
                        parameters={"text": SENTINEL_SENTENCE},
                    ),
                    make_ont_log_row(
                        "unlisted-worker",
                        "2026-12-25T09:01:00Z",
                        "custom_worker_op",
                        role="implementer",
                        parameters={"text": SENTINEL_SENTENCE},
                    ),
                    make_ont_log_row(
                        "rt-intent",
                        "2026-12-25T09:02:00Z",
                        "route_request",
                        parameters={
                            "request": make_obj_ref("request", "req-1"),
                            "subject": make_obj_ref("intent", "w1"),
                        },
                    ),
                    make_ont_log_row(
                        "rt-unit",
                        "2026-12-25T09:03:00Z",
                        "route_request",
                        parameters={
                            "request": make_obj_ref("request", "req-2"),
                            "subject": make_obj_ref("unit", "u1"),
                        },
                    ),
                    make_ont_log_row(
                        "cm-1",
                        "2026-12-25T09:04:00Z",
                        "close_merge",
                        parameters={
                            "merge": make_obj_ref("merge", "merge-1"),
                            "outcome": "landed",
                            "merged_commit": MERGED_COMMIT_OK,
                        },
                    ),
                ],
                "log_refused_rows": [
                    make_ont_log_row(
                        "rq-ab-1T2-ref",
                        "2026-12-25T09:05:00Z",
                        "draft_intent",
                        outcome="refused",
                        request_id="rq-ab-1T2-ref",
                        parameters={"words": SENTINEL_SENTENCE},
                    )
                ],
                "get": {
                    "merge:merge-1": make_get_obj(
                        "merge",
                        "merge-1",
                        {"repository": "owner/lifecycle-platform", "pull_request": 1},
                    )
                },
            }
        )
        res, inp = self.collect()
        self.assertEqual(res.returncode, 0, res.stderr)
        assert inp is not None
        rows = {r["id"]: r for r in inp["log"]}
        self.assertIn("unlisted-lead", rows)
        self.assertEqual(rows["unlisted-lead"]["p"], {})
        self.assertNotIn("unlisted-worker", rows)
        self.assertEqual(rows["rt-intent"]["p"].get("subject"), "w1")
        self.assertNotIn("subject", rows["rt-unit"]["p"])
        self.assertNotIn("merged_commit", rows["cm-1"]["p"])
        self.assertNotIn(MERGED_COMMIT_OK, json.dumps(inp))
        self.assertIn("merge-1", inp["specs"])
        ref_id = hashlib.sha256(b"rq-ab-1T2-ref").hexdigest()[:32]
        ref = rows[ref_id]
        self.assertEqual(
            (ref["id"], ref["at"], ref["type"], ref["outcome"]),
            (ref_id, "2026-12-25T09:05:00Z", "draft_intent", "refused"),
        )
        self.assertNotIn("rq-ab-1T2-ref", res.stdout)
        self.assertTrue(set(ref.keys()) <= {"id", "at", "type", "outcome", "session", "role", "keys", "p"})
        self.assertFalse(ref.get("session"))
        self.assertFalse(ref.get("role"))
        self.assertFalse(ref.get("keys"))
        self.assertFalse(ref.get("p"))
        # merged_commit and raw request_id are absent from state once R9 has read its change.
        for p in self.state.rglob("*"):
            if p.is_file():
                body = p.read_text(encoding="utf-8", errors="ignore")
                self.assertNotIn(MERGED_COMMIT_OK, body)
                self.assertNotIn("rq-ab-1T2-ref", body)

    # spec: specs/ap/observatory.md#R7
    # spec: specs/ap/observatory.md#R20
    def test_privacy_sentinels_never_in_state_or_record(self) -> None:
        self.set_git_fixture({"commits": {MERGED_COMMIT_OK: {"files": ["specs/ap/observatory.md"]}}})
        poison = {
            "words": f"{SENTINEL_SENTENCE} {SENTINEL_HANGUL} {SENTINEL_EMAIL} {SENTINEL_PATH} {SENTINEL_HEX40}",
            "reading": SENTINEL_SENTENCE,
            "statement": SENTINEL_HANGUL,
            "notes": SENTINEL_EMAIL,
            "text": SENTINEL_PATH,
            "evidence": SENTINEL_HEX40,
            "reason": SENTINEL_SENTENCE,
            "detail": SENTINEL_HEX40_UPPER,
            "summary": SENTINEL_JAMO,
            "answer": SENTINEL_HANGUL,
            "default_answer": SENTINEL_SENTENCE,
            "why": SENTINEL_EMAIL,
            "outcome_note": SENTINEL_PATH,
            "extra_secret": SENTINEL_HEX40,
        }
        self.set_ont_fixture(
            {
                "log_applied_rows": [
                    make_ont_log_row(
                        "rr-1",
                        "2026-12-25T08:00:00Z",
                        "record_request",
                        edits=[{"change": "initial", "id": make_obj_ref("request", "req-1")}],
                        parameters={**poison, "said_at": "2026-12-25T08:00:00Z"},
                    ),
                    make_ont_log_row(
                        "di-1",
                        "2026-12-25T08:05:00Z",
                        "draft_intent",
                        edits=[{"change": "initial", "id": make_obj_ref("intent", "work-1")}],
                        parameters={**poison, "intent": make_obj_ref("intent", "work-1"), "origin": make_obj_ref("request", "req-1")},
                    ),
                    make_ont_log_row(
                        "aq-1",
                        "2026-12-25T08:10:00Z",
                        "ask_question",
                        edits=[{"change": "initial", "id": make_obj_ref("question", "q-1")}],
                        parameters={**poison, "intent": make_obj_ref("intent", "work-1"), "class": "decision", "to": "user"},
                    ),
                    make_ont_log_row(
                        "cm-1",
                        "2026-12-25T08:15:00Z",
                        "close_merge",
                        edits=[{"change": "update", "id": make_obj_ref("merge", "merge-1")}],
                        parameters={**poison, "merge": make_obj_ref("merge", "merge-1"), "outcome": "landed", "merged_commit": MERGED_COMMIT_OK},
                    ),
                ],
                "log_refused_rows": [
                    make_ont_log_row(
                        f"ref-{SENTINEL_SENTENCE}",
                        "2026-12-25T08:20:00Z",
                        "record_request",
                        outcome="refused",
                        request_id=f"ref-{SENTINEL_SENTENCE}",
                        parameters=poison,
                    )
                ],
                "search": {
                    "intent": [
                        make_search_obj(
                            "intent",
                            "work-1",
                            {
                                **poison,
                                "status": "confirmed",
                                "directory": "/root/workspace/work/ws-1",
                            },
                        )
                    ],
                    "question": [
                        make_search_obj(
                            "question",
                            "q-1",
                            {
                                **poison,
                                "state": "open",
                                "to": "user",
                                "class": "decision",
                                "intent": make_obj_ref("intent", "work-1"),
                                "asked_at": "2026-12-25T08:10:00Z",
                            },
                        )
                    ],
                    "hold": [
                        make_search_obj(
                            "hold",
                            "h-1",
                            {
                                **poison,
                                "status": "active",
                                "subject": make_obj_ref("intent", "work-1"),
                            },
                        )
                    ],
                    "finding": [
                        make_search_obj(
                            "finding",
                            "watch-host-1",
                            {
                                **poison,
                                "detector": f"watch:host {SENTINEL_SENTENCE}",
                                "severity": "act",
                                "state": "open",
                                "first_seen_at": "2026-12-25T08:00:00Z",
                                "summary": f"bad {SENTINEL_SENTENCE}",
                            },
                        )
                    ],
                },
                "get": {
                    "merge:merge-1": make_get_obj(
                        "merge",
                        "merge-1",
                        {**poison, "repository": "owner/lifecycle-platform", "pull_request": 9},
                    )
                },
            }
        )
        self.set_herdr_fixture(
            {
                "payload": {
                    "result": {
                        "agents": [
                            make_herdr_agent("s-title-sent", SENTINEL_SENTENCE, state="working", cwd="/root/workspace/work/ws-1"),
                            make_herdr_agent("s-title-path", SENTINEL_PATH, state="idle", cwd="/root/workspace/work/ws-1"),
                            make_herdr_agent("s-cwd-out", "lead-out-1", state="working", cwd=SENTINEL_PATH),
                        ]
                    }
                }
            }
        )
        c_res, c_inp = self.collect()
        self.assertEqual(c_res.returncode, 0, c_res.stderr)
        assert c_inp is not None
        for s in ALL_SENTINELS:
            self.assertNotIn(s, c_res.stdout, f"sentinel leaked into collect stdout: {s!r}")
        panes_by_s = {p["session"]: p for p in c_inp["panes"]}
        self.assertIsNone(panes_by_s["s-title-sent"]["name"])
        self.assertIsNone(panes_by_s["s-title-path"]["name"])
        self.assertEqual(panes_by_s["s-cwd-out"]["name"], "lead-out-1")
        self.assertIsNone(panes_by_s["s-cwd-out"]["directory"])
        res = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
        self.assertEqual(res.returncode, 0, res.stderr)
        rec_text = self.out.read_text(encoding="utf-8")
        for s in ALL_SENTINELS:
            self.assertNotIn(s, rec_text, f"sentinel leaked into record: {s!r}")
        for p in self.state.rglob("*"):
            if p.is_file():
                body = p.read_text(encoding="utf-8", errors="ignore")
                for s in ALL_SENTINELS:
                    self.assertNotIn(s, body, f"sentinel leaked into state {p.name}: {s!r}")
        chk = self.run_cli(["check", str(self.out)])
        self.assertEqual((chk.returncode, chk.stdout, chk.stderr), (0, "", ""))

    # spec: specs/ap/observatory.md#R6
    def test_ont_get_only_caches_unavailable_and_resolve_specs_retries(self) -> None:
        from unittest import mock

        mod = self._mod()
        commit_ok = "e1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
        self.set_git_fixture({"commits": {commit_ok: {"files": ["specs/ap/observatory.md"]}}})
        rows = [
            make_ont_log_row("u-timeout", "2026-12-25T10:00:00Z", "record_use", parameters={"unit": make_obj_ref("unit", "u-to")}),
            make_ont_log_row("u-refuse", "2026-12-25T10:01:00Z", "record_use", parameters={"unit": make_obj_ref("unit", "u-ref")}),
            make_ont_log_row("u-exit", "2026-12-25T10:02:00Z", "record_use", parameters={"unit": make_obj_ref("unit", "u-ex")}),
            make_ont_log_row("u-bad", "2026-12-25T10:03:00Z", "record_use", parameters={"unit": make_obj_ref("unit", "u-bad")}),
            make_ont_log_row("u-miss", "2026-12-25T10:04:00Z", "record_use", parameters={"unit": make_obj_ref("unit", "u-miss")}),
            make_ont_log_row("m-retry", "2026-12-25T10:05:00Z", "close_merge", parameters={"merge": make_obj_ref("merge", "m-ret"), "outcome": "landed", "merged_commit": commit_ok}),
            make_ont_log_row("m-miss", "2026-12-25T10:06:00Z", "close_merge", parameters={"merge": make_obj_ref("merge", "m-miss"), "outcome": "landed", "merged_commit": MERGED_COMMIT_OK}),
        ]
        self.set_ont_fixture(
            {
                "log_applied_rows": rows,
                "search": {"intent": [make_search_obj("intent", "w1", {"status": "confirmed"})]},
                "get_raw": {
                    "unit:u-ref": {"rc": 2, "raw": '{"status":"refused","code":"busy"}\n'},
                    "unit:u-ex": {"rc": 3, "raw": '{"status":"ok","result":{"objects":[]}}\n'},
                    "unit:u-bad": {"rc": 0, "raw": "{not json\n"},
                    "merge:m-ret": {"rc": 2, "raw": '{"status":"refused","code":"busy"}\n'},
                },
            }
        )
        orig_run = mod.run_cmd

        def timeout_for_u_to(argv: list[str], stdin_bytes: bytes | None = None) -> tuple[int | None, bytes]:
            if argv == ["ont", "get"] and stdin_bytes and b'"u-to"' in stdin_bytes:
                return None, b""
            return orig_run(argv, stdin_bytes)

        old_env = dict(os.environ)
        os.environ.update(self.env)
        try:
            with mock.patch.object(mod, "run_cmd", side_effect=timeout_for_u_to):
                inp1, fatal1 = mod.do_collect(str(self.state), parse_iso(READ_AT))
        finally:
            os.environ.clear()
            os.environ.update(old_env)
        self.assertFalse(fatal1)
        gc1 = json.loads((self.state / "get_cache.json").read_text(encoding="utf-8"))
        self.assertEqual(gc1, {"unit:u-miss": None, "merge:m-miss": None})
        r1 = {r["id"]: r for r in inp1["log"]}
        for rid in ("u-timeout", "u-refuse", "u-exit", "u-bad", "u-miss"):
            self.assertNotIn("intent", r1[rid]["p"])
        self.assertEqual(inp1["specs"], [])

        # Second run: all transient failures succeed; unavailable keys are not asked again.
        (self.fixtures / "ont-calls.jsonl").unlink(missing_ok=True)
        self.set_ont_fixture(
            {
                "log_applied_rows": rows,
                "search": {"intent": [make_search_obj("intent", "w1", {"status": "confirmed"})]},
                "get": {
                    "unit:u-to": make_get_obj("unit", "u-to", {"intent": make_obj_ref("intent", "w1")}),
                    "unit:u-ref": make_get_obj("unit", "u-ref", {"intent": make_obj_ref("intent", "w1")}),
                    "unit:u-ex": make_get_obj("unit", "u-ex", {"intent": make_obj_ref("intent", "w1")}),
                    "unit:u-bad": make_get_obj("unit", "u-bad", {"intent": make_obj_ref("intent", "w1")}),
                    "merge:m-ret": make_get_obj("merge", "m-ret", {"repository": "owner/lifecycle-platform"}),
                },
            }
        )
        res2, inp2 = self.collect()
        self.assertEqual(res2.returncode, 0, res2.stderr)
        assert inp2 is not None
        gets2 = sorted(f"{c['body']['id']['object_type']}:{c['body']['id']['native_key']}" for c in self.read_calls("ont") if c["argv"][0] == "get")
        self.assertEqual(gets2, ["merge:m-ret", "unit:u-bad", "unit:u-ex", "unit:u-ref", "unit:u-to"])
        r2 = {r["id"]: r for r in inp2["log"]}
        for rid in ("u-timeout", "u-refuse", "u-exit", "u-bad"):
            self.assertEqual(r2[rid]["p"].get("intent"), "w1")
        self.assertNotIn("intent", r2["u-miss"]["p"])
        self.assertEqual(inp2["specs"], ["m-ret"])

    # spec: specs/ap/observatory.md#R6
    def test_interrupted_run_keeps_merged_commit_before_log(self) -> None:
        from unittest import mock

        mod = self._mod()
        self.set_git_fixture({"commits": {MERGED_COMMIT_OK: {"files": ["specs/ap/observatory.md"]}}})
        row = make_ont_log_row(
            "cm-int",
            "2026-12-25T10:00:00Z",
            "close_merge",
            parameters={"merge": make_obj_ref("merge", "m-int"), "outcome": "landed", "merged_commit": MERGED_COMMIT_OK},
        )
        self.set_ont_fixture(
            {
                "log_applied_rows": [row],
                "get": {"merge:m-int": make_get_obj("merge", "m-int", {"repository": "owner/lifecycle-platform"})},
            }
        )
        orig_save = mod.save_state

        def fail_log_save(state_dir: str, name: str, data: object) -> None:
            if name == "log.json":
                raise OSError(errno.EIO, "simulated log save failure")
            orig_save(state_dir, name, data)

        old_env = dict(os.environ)
        os.environ.update(self.env)
        try:
            with mock.patch.object(mod, "save_state", side_effect=fail_log_save):
                with self.assertRaises(OSError):
                    mod.do_collect(str(self.state), parse_iso(READ_AT))
        finally:
            os.environ.clear()
            os.environ.update(old_env)
        self.assertFalse((self.state / "log.json").exists())
        mc_saved = json.loads((self.state / "merged_commits.json").read_text(encoding="utf-8"))
        self.assertEqual(mc_saved, {"m-int": MERGED_COMMIT_OK})

        # Transient log failure must not drop pending merged_commits.json.
        self.set_ont_fixture({"log_fail": True})
        res_fail, inp_fail = self.collect()
        self.assertEqual(res_fail.returncode, 0, res_fail.stderr)
        assert inp_fail is not None
        mc_after_fail = json.loads((self.state / "merged_commits.json").read_text(encoding="utf-8"))
        self.assertEqual(mc_after_fail, {"m-int": MERGED_COMMIT_OK})

        # Next successful run resolves the spec and clears merged_commits.json.
        self.set_ont_fixture(
            {
                "log_applied_rows": [row],
                "get": {"merge:m-int": make_get_obj("merge", "m-int", {"repository": "owner/lifecycle-platform"})},
            }
        )
        res2, inp2 = self.collect()
        self.assertEqual(res2.returncode, 0, res2.stderr)
        assert inp2 is not None
        self.assertEqual(inp2["specs"], ["m-int"])
        self.assertEqual(json.loads((self.state / "merged_commits.json").read_text(encoding="utf-8")), {})

    # spec: specs/ap/observatory.md#R6
    def test_state_files_wrong_shape_treated_as_first_time(self) -> None:
        self.state.mkdir(parents=True, exist_ok=True)
        for bad_row in (
            {"id": "a1", "at": "2026-12-25T10:00:00Z", "type": "amend_intent", "outcome": "applied", "p": {}},
            {"id": "a1", "at": "2026-12-25T10:00:00Z", "type": "amend_intent", "outcome": "applied", "keys": {}},
            {"id": "a1", "at": "2026-12-25T10:00:00Z", "type": "amend_intent", "outcome": "applied", "keys": "bad", "p": {}},
            {"id": "a1", "at": "2026-12-25T10:00:00Z", "type": "amend_intent", "outcome": "applied", "keys": {}, "p": []},
        ):
            (self.fixtures / "ont-calls.jsonl").unlink(missing_ok=True)
            (self.state / "log.json").write_text(json.dumps([bad_row]), encoding="utf-8")
            res, inp = self.collect()
            self.assertEqual(res.returncode, 0, f"bad_row={bad_row} stderr={res.stderr}")
            assert inp is not None
            log_calls = [c for c in self.read_calls("ont") if c["argv"][0] == "log" and c["body"].get("outcome") != "refused"]
            self.assertEqual(log_calls[0]["body"]["since"], WINDOW_FLOOR)

        # Wrong shape in every other state file, with store_heads and panes failing too.
        wrong_files = {
            "sources.json": [],
            "log.json": {},
            "names.json": [],
            "heads.json": {"intents": ["bad", {"key": "w1"}], "questions": [123], "holds": [None]},
            "panes.json": ["bad", {"session": "s1"}],
            "merged_commits.json": [],
            "specs.json": {},
            "get_cache.json": {"run:r1": "bad", "unit:u1": [1, 2]},
        }
        for name, val in wrong_files.items():
            (self.state / name).write_text(json.dumps(val), encoding="utf-8")
        self.set_ont_fixture(
            {
                "log_applied_rows": [
                    make_ont_log_row("cr-1", "2026-12-25T10:00:00Z", "close_run", parameters={"run": make_obj_ref("run", "r1")})
                ],
                "search_fail": ["intent", "question", "hold"],
                "get": {
                    "run:r1": make_get_obj("run", "r1", {"intent": make_obj_ref("intent", "w1"), "role": "implementer", "model": "opus"})
                },
            }
        )
        self.set_herdr_fixture({"fail": True})
        res, inp = self.collect()
        self.assertEqual(res.returncode, 0, res.stderr)
        assert inp is not None
        self.assertEqual(inp["intents"], [])
        self.assertEqual(inp["panes"], [])
        self.assertEqual(inp["names"], {})
        self.assertEqual(inp["log"][0]["p"].get("intent"), "w1")
        gc = json.loads((self.state / "get_cache.json").read_text(encoding="utf-8"))
        self.assertEqual(gc.get("run:r1"), {"intent": "w1", "role": "other", "model": "opus"})
        self.assertNotIn("unit:u1", gc)

    # spec: specs/ap/observatory.md#R6
    def test_page_limit_with_continuation_marks_source_not_ok(self) -> None:
        from unittest import mock

        mod = self._mod()

        def make_pager(infinite_target: str):
            counter = {"n": 0}

            def fake_ont_call(subcmd: str, req: dict) -> dict | None:
                counter["n"] += 1
                cont = f"p:{counter['n']}"
                if subcmd == "log":
                    out = req.get("outcome", "applied")
                    if (infinite_target == "log_applied" and out != "refused") or (infinite_target == "log_refused" and out == "refused"):
                        return {"rows": [make_ont_log_row(f"r-{counter['n']}", "2026-12-25T10:00:00Z", "amend_intent")], "continuation": cont}
                    return {"rows": [], "continuation": None}
                ot = req.get("object_type")
                if (infinite_target == "heads" and ot == "intent") or (infinite_target == "alerts" and ot == "finding"):
                    return {"objects": [make_search_obj(ot, f"k-{counter['n']}", {})], "continuation": cont}
                return {"objects": [], "continuation": None}

            return fake_ont_call

        old_env = dict(os.environ)
        os.environ.update(self.env)
        try:
            for target, src_id in (
                ("log_applied", "store_log"),
                ("log_refused", "store_log"),
                ("heads", "store_heads"),
                ("alerts", "alerts"),
            ):
                with mock.patch.object(mod, "ont_call", side_effect=make_pager(target)):
                    inp, _ = mod.do_collect(str(self.state), parse_iso(READ_AT))
                smap = {s["id"]: s for s in inp["sources"]}
                self.assertFalse(smap[src_id]["ok"], f"expected {src_id} ok=False for {target}")
        finally:
            os.environ.clear()
            os.environ.update(old_env)

    # spec: specs/ap/observatory.md#R6
    def test_repeated_continuation_marks_source_not_ok(self) -> None:
        from unittest import mock

        mod = self._mod()

        def make_loop_pager(loop_target: str):
            calls = {"n": 0}

            def fake_ont_call(subcmd: str, req: dict) -> dict | None:
                calls["n"] += 1
                if subcmd == "log":
                    out = req.get("outcome", "applied")
                    if (loop_target == "log_applied" and out != "refused") or (loop_target == "log_refused" and out == "refused"):
                        cont = "tok:dup"
                        return {"rows": [make_ont_log_row(f"r-{calls['n']}", "2026-12-25T10:00:00Z", "amend_intent")], "continuation": cont}
                    return {"rows": [], "continuation": None}
                ot = req.get("object_type")
                if (loop_target == "heads" and ot == "intent") or (loop_target == "alerts" and ot == "finding"):
                    return {"objects": [make_search_obj(ot, f"k-{calls['n']}", {})], "continuation": "tok:dup"}
                return {"objects": [], "continuation": None}

            return fake_ont_call

        old_env = dict(os.environ)
        os.environ.update(self.env)
        try:
            for target, src_id in (
                ("log_applied", "store_log"),
                ("log_refused", "store_log"),
                ("heads", "store_heads"),
                ("alerts", "alerts"),
            ):
                with mock.patch.object(mod, "ont_call", side_effect=make_loop_pager(target)):
                    inp, _ = mod.do_collect(str(self.state), parse_iso(READ_AT))
                smap = {s["id"]: s for s in inp["sources"]}
                self.assertFalse(smap[src_id]["ok"], f"expected {src_id} ok=False for repeated continuation on {target}")
        finally:
            os.environ.clear()
            os.environ.update(old_env)

    # spec: specs/ap/observatory.md#R6
    def test_ont_get_failure_sets_store_log_not_ok_and_saves_log(self) -> None:
        # Case 1: enrichment ont get fails without unavailable.
        st1 = self.root / "state-get-fail-1"
        out1 = self.root / "out-get-fail-1.json"
        row_u = make_ont_log_row(
            "ru-1",
            "2026-12-25T10:00:00Z",
            "record_use",
            parameters={"unit": make_obj_ref("unit", "u-1")},
        )
        self.set_ont_fixture(
            {
                "log_applied_rows": [row_u],
                "search": {"intent": [make_search_obj("intent", "w1", {"status": "confirmed"})]},
                "get_raw": {"unit:u-1": {"rc": 2, "raw": '{"status":"refused","code":"busy"}\n'}},
            }
        )
        r1 = self.run_cli(["run", "--state", str(st1), "--out", str(out1), "--now", READ_AT])
        self.assertEqual(r1.returncode, 0, r1.stderr)
        rec1 = json.loads(out1.read_text(encoding="utf-8"))
        sl1 = {s["id"]: s for s in rec1["sources"]}["store_log"]
        self.assertFalse(sl1["ok"])
        self.assertIsNone(sl1["read_at"])
        saved1 = json.loads((st1 / "log.json").read_text(encoding="utf-8"))
        self.assertEqual([r["id"] for r in saved1], ["ru-1"])
        self.assertEqual(self.run_cli(["check", str(out1)]).returncode, 0)

        self.set_ont_fixture(
            {
                "log_applied_rows": [row_u],
                "search": {"intent": [make_search_obj("intent", "w1", {"status": "confirmed"})]},
                "get": {"unit:u-1": make_get_obj("unit", "u-1", {"intent": make_obj_ref("intent", "w1")})},
            }
        )
        r1b = self.run_cli(["run", "--state", str(st1), "--out", str(out1), "--now", READ_AT])
        self.assertEqual(r1b.returncode, 0, r1b.stderr)
        rec1b = json.loads(out1.read_text(encoding="utf-8"))
        sl1b = {s["id"]: s for s in rec1b["sources"]}["store_log"]
        self.assertTrue(sl1b["ok"])
        self.assertEqual(sl1b["read_at"], READ_AT)
        saved1b = json.loads((st1 / "log.json").read_text(encoding="utf-8"))
        self.assertEqual(saved1b[0]["p"].get("intent"), "w1")

        # Case 2: resolve_specs ont get fails without unavailable.
        st2 = self.root / "state-get-fail-2"
        out2 = self.root / "out-get-fail-2.json"
        self.set_git_fixture({"commits": {MERGED_COMMIT_OK: {"files": ["specs/ap/observatory.md"]}}})
        row_m = make_ont_log_row(
            "cm-1",
            "2026-12-25T10:05:00Z",
            "close_merge",
            parameters={"merge": make_obj_ref("merge", "m-1"), "outcome": "landed", "merged_commit": MERGED_COMMIT_OK},
        )
        self.set_ont_fixture(
            {
                "log_applied_rows": [row_m],
                "get_raw": {"merge:m-1": {"rc": 2, "raw": '{"status":"refused","code":"busy"}\n'}},
            }
        )
        r2 = self.run_cli(["run", "--state", str(st2), "--out", str(out2), "--now", READ_AT])
        self.assertEqual(r2.returncode, 0, r2.stderr)
        rec2 = json.loads(out2.read_text(encoding="utf-8"))
        self.assertFalse({s["id"]: s for s in rec2["sources"]}["store_log"]["ok"])
        self.assertEqual([r["id"] for r in json.loads((st2 / "log.json").read_text(encoding="utf-8"))], ["cm-1"])
        self.assertEqual(json.loads((st2 / "merged_commits.json").read_text(encoding="utf-8")), {"m-1": MERGED_COMMIT_OK})

        self.set_ont_fixture(
            {
                "log_applied_rows": [row_m],
                "get": {"merge:m-1": make_get_obj("merge", "m-1", {"repository": "owner/lifecycle-platform"})},
            }
        )
        r2b = self.run_cli(["run", "--state", str(st2), "--out", str(out2), "--now", READ_AT])
        self.assertEqual(r2b.returncode, 0, r2b.stderr)
        rec2b = json.loads(out2.read_text(encoding="utf-8"))
        self.assertTrue({s["id"]: s for s in rec2b["sources"]}["store_log"]["ok"])
        self.assertEqual(json.loads((st2 / "specs.json").read_text(encoding="utf-8")), ["m-1"])

    # spec: specs/ap/observatory.md#R5
    # spec: specs/ap/observatory.md#R7
    # spec: specs/ap/observatory.md#R21
    def test_refused_rows_without_request_id_and_hold_on_a_task_are_no_fault(self) -> None:
        # spec: specs/ap/observatory.md#R5
        twin = make_ont_log_row("", "2026-12-25T07:26:15Z", "waive_criterion", outcome="refused", request_id="x")
        del twin["request_id"]
        other = {**twin, "submitted_at": "2026-12-25T07:26:14Z"}
        self.set_ont_fixture({
            "log_refused_rows": [dict(twin), dict(twin), other],
            "search": {"hold": [
                make_search_obj("hold", "h-task", {"task": "ws-a", "status": "active"}),
                make_search_obj("hold", "h-sub", {"subject": make_obj_ref("host", "local"), "status": "active"}),
            ]},
        })
        for _ in range(2):
            _, inputs = self.collect()
            ok = {s["id"]: s["ok"] for s in inputs["sources"]}
            self.assertTrue(ok["store_log"])
            self.assertTrue(ok["store_heads"])
            self.assertEqual(len([r for r in inputs["log"] if r["outcome"] == "refused"]), 3)
            self.assertEqual(inputs["holds"], [{"type": "host", "key": "local"}])

    def test_malformed_items_set_source_not_ok_and_keep_rest(self) -> None:
        # 1. store_log: malformed rows fault store_log, keep & save valid rows, and run exits 0 even on first run.
        self.set_ont_fixture(
            {
                "log_applied_rows": [
                    "not-a-dict",
                    make_ont_log_row("bad-at", "not-a-time", "amend_intent"),
                    make_ont_log_row("Bad Type", "2026-12-25T06:00:00Z", "Bad Type"),
                    make_ont_log_row("bad-out", "2026-12-25T06:00:00Z", "amend_intent", outcome="maybe"),
                    make_ont_log_row("", "2026-12-25T06:00:00Z", "amend_intent"),
                    make_ont_log_row(
                        "ok-app",
                        "2026-12-25T06:01:00Z",
                        "record_session",
                        session="11111111-2222-3333-4444-555555555555",
                        parameters={
                            "intent": make_obj_ref("intent", "w-keep"),
                            "role": "alpha, beta-gamma delta",
                            "model": "opus",
                            "repository": "bad repo",
                            "started_at": "2026-12-25T05:00:00Z",
                            "ended_at": "not-a-time",
                        },
                    ),
                ],
                "log_refused_rows": [
                    make_ont_log_row("", "2026-12-25T06:02:00Z", "draft_intent", outcome="refused", request_id=""),
                    make_ont_log_row("rq-ab-1T2-ok", "2026-12-25T06:03:00Z", "draft_intent", outcome="refused", request_id="rq-ab-1T2-ok"),
                ],
                "search": {
                    "intent": [
                        "bad-intent",
                        make_search_obj("intent", "Bad Key", {"status": "confirmed"}),
                        make_search_obj("intent", "w-bad-st", {"status": "bogus"}),
                        make_search_obj("intent", "w-closed-no-at", {"status": "met"}),
                        make_search_obj("intent", "w-old", {"status": "met", "closed_at": "2026-12-25T00:44:31Z"}),
                        make_search_obj("intent", "w-keep", {"status": "confirmed", "directory": "/root/workspace/work/ws-ok"}),
                    ],
                    "question": [
                        "bad-q",
                        make_search_obj("question", "Bad Key", {"to": "user", "asked_at": "2026-12-25T06:00:00Z"}),
                        make_search_obj("question", "q-no-to", {"asked_at": "2026-12-25T06:00:00Z"}),
                        make_search_obj("question", "q-no-at", {"to": "user"}),
                        make_search_obj("question", "q-dl", {"to": "design_lead", "asked_at": "2026-12-25T06:00:00Z"}),
                        make_search_obj("question", "q-keep", {"to": "user", "class": "decision", "intent": make_obj_ref("intent", "w-keep"), "asked_at": "2026-12-25T06:00:00Z", "from": "A1 2b"}),
                    ],
                    "hold": [
                        "bad-hold",
                        make_search_obj("hold", "h-bad", {"subject": "not-a-ref"}),
                        make_search_obj("hold", "h-keep", {"subject": make_obj_ref("intent", "w-keep")}),
                    ],
                    "finding": [
                        "bad-finding",
                        make_search_obj("finding", "f-no-det", {"severity": "act", "first_seen_at": "2026-12-25T06:00:00Z"}),
                        make_search_obj("finding", "f-non-watch", {"detector": "Aa a1b2c3, a-b c d e", "severity": "act", "first_seen_at": "2026-12-25T06:00:00Z"}),
                        make_search_obj("finding", "Bad Key", {"detector": "watch:bad", "severity": "act", "first_seen_at": "2026-12-25T06:00:00Z"}),
                        make_search_obj("finding", "f-bad-sev", {"detector": "watch:sev", "severity": "weird", "first_seen_at": "2026-12-25T06:00:00Z"}),
                        make_search_obj("finding", "f-no-at", {"detector": "watch:at", "severity": "act"}),
                        make_search_obj("finding", "watch-host-keep", {"detector": "watch:host", "severity": "act", "first_seen_at": "2026-12-25T06:00:00Z"}),
                    ],
                },
            }
        )
        self.set_herdr_fixture(
            {
                "payload": {
                    "result": {
                        "agents": [
                            "bad-agent",
                            {"agent_session": "not-a-dict", "agent_status": "working", "terminal_title_stripped": "lead-bad-1", "cwd": "/tmp"},
                            make_herdr_agent("bad session", "lead-bad-2"),
                            {"agent_status": "working", "terminal_title_stripped": "lead-no-sess-1", "cwd": "/tmp"},
                            {"agent_session": {"value": ""}, "agent_status": "working", "terminal_title_stripped": "lead-no-sess-2", "cwd": "/tmp"},
                            make_herdr_agent("11111111-2222-3333-4444-555555555555", "lead-ok-1", state="working", cwd="/root/workspace/work/ws-ok"),
                        ]
                    }
                }
            }
        )
        # server: one malformed JSON line + one line missing free_bytes + one valid line.
        self._write_host_file(
            "var/lib/agent-platform/measure/disk.jsonl",
            "{bad\n"
            + json.dumps({"at": "2026-12-25T07:00:00Z", "fs": {}}) + "\n"
            + json.dumps({"at": "2026-12-25T08:00:00Z", "fs": {"free_bytes": 20_000_000_000}}) + "\n",
        )
        # files: one regular file where dir is expected + one valid dir with file in window.
        ws_ok = self.fs_root / "root/workspace/work/ws-ok"
        (ws_ok / "interview").mkdir(parents=True)
        note = ws_ok / "interview/note.md"
        note.write_text("x", encoding="utf-8")
        self._set_mtime(note, "2026-12-25T09:00:00Z")
        ws_file = self.fs_root / "root/workspace/work/ws-not-dir"
        ws_file.write_text("x", encoding="utf-8")

        res_run = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
        self.assertEqual(res_run.returncode, 0, res_run.stderr)
        res_col, inp = self.collect()
        self.assertEqual(res_col.returncode, 0, res_col.stderr)
        assert inp is not None
        smap = {s["id"]: s["ok"] for s in inp["sources"]}
        self.assertFalse(smap["store_log"])
        self.assertFalse(smap["store_heads"])
        self.assertFalse(smap["alerts"])
        self.assertFalse(smap["panes"])
        self.assertFalse(smap["server"])
        ref_id = hashlib.sha256(b"rq-ab-1T2-ok").hexdigest()[:32]
        self.assertEqual({r["id"] for r in inp["log"]}, {"ok-app", ref_id})
        self.assertEqual([i["key"] for i in inp["intents"]], ["w-keep"])
        self.assertEqual([q["key"] for q in inp["questions"]], ["q-keep"])
        self.assertIsNone(inp["questions"][0]["from_session"])
        self.assertEqual(inp["holds"], [{"type": "intent", "key": "w-keep"}])
        self.assertEqual([f["key"] for f in inp["findings"]], ["watch-host-keep"])
        self.assertEqual([p["session"] for p in inp["panes"]], ["11111111-2222-3333-4444-555555555555"])
        self.assertEqual(inp["host"]["server"]["disk_series"], [{"at": "2026-12-25T08:00:00Z", "free_bytes": 20_000_000_000}])
        # Saved in state.
        self.assertEqual({r["id"] for r in json.loads((self.state / "log.json").read_text(encoding="utf-8"))}, {"ok-app", ref_id})
        self.assertEqual([i["key"] for i in json.loads((self.state / "heads.json").read_text(encoding="utf-8"))["intents"]], ["w-keep"])
        self.assertEqual([p["session"] for p in json.loads((self.state / "panes.json").read_text(encoding="utf-8"))], ["11111111-2222-3333-4444-555555555555"])

        # files: existing non-dir sets files ok=False while still keeping valid dir results.
        self.set_ont_fixture(
            {
                "search": {
                    "intent": [
                        make_search_obj("intent", "w-ok", {"status": "confirmed", "directory": "/root/workspace/work/ws-ok"}),
                        make_search_obj("intent", "w-nd", {"status": "confirmed", "directory": "/root/workspace/work/ws-not-dir"}),
                    ]
                }
            }
        )
        res_f, inp_f = self.collect()
        self.assertEqual(res_f.returncode, 0, res_f.stderr)
        assert inp_f is not None
        self.assertFalse({s["id"]: s["ok"] for s in inp_f["sources"]}["files"])
        self.assertEqual([(f["directory"], f["station"], f["n"]) for f in inp_f["files"]], [("ws-ok", "interview", 1)])

        # Rule exclusions are NOT faults: bad param, pane without session, design_lead question, old closed intent, non-watch detector.
        self._install_default_host()
        self.set_ont_fixture(
            {
                "log_applied_rows": [
                    make_ont_log_row(
                        "ok-param",
                        "2026-12-25T06:10:00Z",
                        "start_unit_review",
                        parameters={"intent": "Bad Intent", "model": "opus", "repository": "Bad/Repo", "pull_request": "nope"},
                    )
                ],
                "search": {
                    "intent": [
                        make_search_obj("intent", "w-old", {"status": "met", "closed_at": "2026-12-25T00:44:31Z"}),
                    ],
                    "question": [
                        make_search_obj("question", "q-dl", {"to": "design_lead", "asked_at": "2026-12-25T06:00:00Z"}),
                    ],
                    "finding": [
                        make_search_obj("finding", "f-nw", {"detector": "Aa a1b2c3, a-b c d e", "severity": "act", "first_seen_at": "2026-12-25T06:00:00Z"}),
                    ],
                },
            }
        )
        self.set_herdr_fixture(
            {
                "payload": {
                    "result": {
                        "agents": [
                            {"agent_status": "working", "terminal_title_stripped": "lead-none-1", "cwd": "/tmp"},
                            {"agent_session": {"value": ""}, "agent_status": "working", "terminal_title_stripped": "lead-none-2", "cwd": "/tmp"},
                            {"agent_session": None, "pane_id": "w9:p1", "terminal_id": "term_agy_1", "agent_status": "working", "terminal_title_stripped": "lead-none-3", "cwd": "/root/workspace/work/ws-agy-lead"},
                        ]
                    }
                }
            }
        )
        res_clean, inp_clean = self.collect(state=self.root / "state-clean")
        self.assertEqual(res_clean.returncode, 0, res_clean.stderr)
        assert inp_clean is not None
        smap_c = {s["id"]: s["ok"] for s in inp_clean["sources"]}
        self.assertTrue(smap_c["store_log"], smap_c)
        self.assertTrue(smap_c["store_heads"], smap_c)
        self.assertTrue(smap_c["alerts"], smap_c)
        self.assertTrue(smap_c["panes"], smap_c)
        expected_sess = "pane-" + hashlib.sha256(b'["term_agy_1","w9:p1","ws-agy-lead"]').hexdigest()[:16]
        self.assertEqual(
            inp_clean["panes"],
            [{"session": expected_sess, "name": "lead-none-3", "state": "working", "directory": "ws-agy-lead"}],
        )
        row_p = inp_clean["log"][0]["p"]
        self.assertIsNone(row_p["intent"])
        self.assertIsNone(row_p["repository"])
        self.assertIsNone(row_p["pull_request"])

    # spec: specs/ap/observatory.md#R7
    # spec: specs/ap/observatory.md#R20
    def test_positive_only_allowed_strings_in_state_collect_and_record(self) -> None:
        mod = self._mod()
        phrase = "alpha beta, gamma"
        forbidden = ("words", "reading", "statement", "notes", "text", "evidence")
        poison = {k: phrase for k in forbidden}
        key_re = re.compile(r"^[a-z0-9][a-z0-9._-]{0,95}$")
        hex40_any_re = re.compile(r"[0-9a-fA-F]{40,}")
        hex40_re = re.compile(r"^[0-9a-f]{40}$")
        time_re = re.compile(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$")
        unit_re = re.compile(r"^[A-Za-z0-9@._-]{1,64}$")
        get_types = {ot for ot, _, _, _ in mod.GET_SPECS}
        get_triggers = {
            "criterion": "waive_criterion",
            "question": "answer_question",
            "merge": "mark_merge_installed",
            "review": "close_unit_review",
            "run": "close_run",
            "install": "close_install",
            "unit": "record_use",
        }
        self.assertEqual(set(get_triggers), get_types)
        enums = {
            "observatory-inputs/v1",
            "observatory-record/v2",
            *SOURCE_IDS,
            *STATIONS,
            "applied", "refused",
            "landed", "needs_approval", "conflict", "withdrawn", "check_failed", "other",
            "installed", "not_started", "failed_restored",
            "lead", "other",
            "helium", "neon", "opus", "sonnet", "other",
            "accept", "repair", "abandoned",
            "working", "idle", "blocked", "done", "unknown", "gone",
            "draft", "assumed", "confirmed", "met", "retired",
            "recorded", "file", "none",
            "words", "question_asked", "question_answered", "criterion", "intent_written",
            "design_named", "decision", "run", "review", "merge_asked", "merge_closed",
            "used", "closed",
            "question", "interview", "act", "reminder",
            "open",
            "ok", "failed",
            "storage", "host", "services", "holds", "transcripts", "bypass", "checks", "accounts",
            "parked_act", "clarification",
            "user", "design_lead",
            "info", "urgent",
        }

        def is_key(s: str) -> bool:
            return bool(key_re.fullmatch(s)) and not hex40_any_re.search(s)

        def allowed_str(src: str, path: str, s: str) -> bool:
            if s in enums or time_re.fullmatch(s) or is_key(s):
                return True
            if "/" in s:
                parts = s.split("/")
                if len(parts) == 2 and is_key(parts[0]) and is_key(parts[1]):
                    return True
            if src == "merged_commits.json" and hex40_re.fullmatch(s):
                return True
            if (
                (src == "collect" and re.fullmatch(r"\$\.findings\[[0-9]+\]\.unit", path))
                or (src == "record.json" and re.fullmatch(r"\$\.alerts\.server\[[0-9]+\]\.unit", path))
            ):
                if unit_re.fullmatch(s) and not hex40_any_re.search(s):
                    return True
            return False

        def walk(src: str, val: object, path: str, bad: list[str]) -> None:
            if isinstance(val, str):
                if not allowed_str(src, path, val):
                    bad.append(f"{src}:{path}")
            elif isinstance(val, list):
                for i, item in enumerate(val):
                    walk(src, item, f"{path}[{i}]", bad)
            elif isinstance(val, dict):
                for idx, (k, v) in enumerate(val.items()):
                    if src == "get_cache.json" and path == "$":
                        ok_k = ":" in k and k.split(":", 1)[0] in get_types and is_key(k.split(":", 1)[1])
                    elif src == "heads.json" and re.fullmatch(r"\$\.intents\[[0-9]+\]", path) and k == "_no_dir" and isinstance(v, bool):
                        ok_k = True
                    else:
                        ok_k = is_key(k)
                    if not ok_k:
                        bad.append(f"{src}:{path}.<key[{idx}]>")
                    child = f"{path}.{k}" if ok_k else f"{path}.<key[{idx}]>"
                    walk(src, v, child, bad)

        def write_timed(p: Path, content: str = "x") -> None:
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(content, encoding="utf-8")
            self._set_mtime(p, "2026-12-25T12:00:00Z")

        def install_source(name: str) -> None:
            import shutil

            self._install_default_host()
            self.set_ont_fixture({})
            self.set_herdr_fixture({"payload": {"result": {"agents": []}}})
            self.set_systemctl_fixture({"result": "success"})
            self.set_git_fixture({"commits": {}})
            for dn in (phrase, "ws-pos"):
                dp = self.fs_root / "root/workspace/work" / dn
                if dp.exists():
                    shutil.rmtree(dp)

            ont_data: dict = {}
            if name in ("ont_log", "all"):
                applied = [
                    make_ont_log_row(
                        f"tbl-{idx}",
                        f"2026-12-25T05:{idx:02d}:00Z",
                        atype,
                        session=phrase,
                        role=phrase,
                        edits=[{"change": "initial", "id": make_obj_ref(phrase, phrase)}],
                        parameters={**poison, **{pn: phrase for pn in pns}},
                    )
                    for idx, (atype, pns) in enumerate(sorted(mod.ACTION_PARAMS.items()))
                ]
                applied.extend(
                    [
                        make_ont_log_row("id-phrase-type", "2026-12-25T06:00:00Z", phrase, session=phrase, role=phrase, edits=[{"change": "initial", "id": make_obj_ref(phrase, phrase)}], parameters={**poison, "intent": phrase}),
                        make_ont_log_row(phrase, "2026-12-25T06:01:00Z", "amend_intent", session=phrase, role=phrase, parameters={**poison, "intent": phrase}),
                        make_ont_log_row("id-unlisted-lead", "2026-12-25T06:02:00Z", phrase, session=phrase, role="lead", edits=[{"change": "initial", "id": make_obj_ref(phrase, phrase)}], parameters=poison),
                        make_ont_log_row("rr-ref", "2026-12-25T06:03:00Z", "route_request", session=phrase, role=phrase, parameters={**poison, "request": make_obj_ref("request", phrase), "subject": make_obj_ref("intent", phrase)}),
                        make_ont_log_row("rr-bad-ot", "2026-12-25T06:04:00Z", "route_request", session=phrase, role=phrase, parameters={**poison, "request": "r-ok", "subject": make_obj_ref(phrase, "w-ok")}),
                        make_ont_log_row("rm-owner", "2026-12-25T06:05:00Z", "request_merge", session=phrase, role=phrase, edits=[{"change": "initial", "id": make_obj_ref("merge", "m-pos")}], parameters={**poison, "intent": phrase, "repository": f"owner/{phrase}", "pull_request": 2}),
                        make_ont_log_row("rm-repo", "2026-12-25T06:06:00Z", "request_merge", session=phrase, role=phrase, parameters={**poison, "intent": phrase, "repository": f"{phrase}/repo", "pull_request": 3}),
                        make_ont_log_row("cm-bad", "2026-12-25T06:07:00Z", "close_merge", session=phrase, role=phrase, parameters={**poison, "merge": "m-bad", "outcome": "landed", "merged_commit": phrase}),
                        make_ont_log_row("cm-land", "2026-12-25T06:08:00Z", "close_merge", session=phrase, role=phrase, parameters={**poison, "merge": make_obj_ref("merge", phrase), "outcome": "landed", "merged_commit": MERGED_COMMIT_OK}),
                    ]
                )
                refused = [
                    make_ont_log_row(phrase, "2026-12-25T06:20:00Z", phrase, outcome="refused", request_id=phrase, parameters=poison),
                    make_ont_log_row("ref-phrase-type", "2026-12-25T06:21:00Z", phrase, outcome="refused", request_id="ref-phrase-type", parameters=poison),
                    make_ont_log_row("rq-ab-1T2-pos", "2026-12-25T06:22:00Z", "draft_intent", outcome="refused", request_id="rq-ab-1T2-pos", parameters=poison),
                ]
                ont_data.update({"log_applied_rows": applied, "log_refused_rows": refused})

            if name in ("ont_heads", "all"):
                ont_data["search"] = {
                    "intent": [
                        make_search_obj("intent", phrase, {**poison, "status": "confirmed", "lead_session": phrase, "directory": f"/root/workspace/work/{phrase}", "closed_at": phrase}),
                        make_search_obj("intent", "w-pos", {**poison, "status": "confirmed", "lead_session": phrase, "directory": f"/root/workspace/work/{phrase}", "closed_at": phrase}),
                        make_search_obj("intent", "w-pos-sub", {**poison, "status": "confirmed", "lead_session": phrase, "directory": f"/root/workspace/work/ws-pos/{phrase}", "closed_at": phrase}),
                        make_search_obj("intent", "w-pos-met", {**poison, "status": "met", "lead_session": phrase, "directory": f"/root/workspace/work/{phrase}", "closed_at": phrase}),
                    ],
                    "question": [
                        make_search_obj("question", phrase, {**poison, "state": "open", "to": "user", "class": phrase, "intent": phrase, "asked_at": "2026-12-25T06:00:00Z", "due_at": phrase, "default_answer": phrase, "from": phrase}),
                        make_search_obj("question", "q-pos", {**poison, "state": "open", "to": "user", "class": phrase, "intent": phrase, "asked_at": "2026-12-25T06:00:00Z", "due_at": phrase, "default_answer": phrase, "from": phrase}),
                        make_search_obj("question", "q-pos-at", {**poison, "state": "open", "to": "user", "class": phrase, "intent": phrase, "asked_at": phrase, "due_at": phrase, "default_answer": phrase, "from": "A1 2b"}),
                    ],
                    "hold": [
                        make_search_obj("hold", "h-pos", {**poison, "status": "active", "subject": make_obj_ref(phrase, phrase)}),
                        make_search_obj("hold", "h-pos-i", {**poison, "status": "active", "subject": make_obj_ref("intent", phrase)}),
                    ],
                    "finding": [
                        make_search_obj("finding", phrase, {**poison, "detector": f"watch:{phrase}", "severity": phrase, "state": "open", "first_seen_at": "2026-12-25T06:00:00Z", "summary": f"failed {phrase}.service"}),
                        make_search_obj("finding", "watch-pos", {**poison, "detector": f"watch {phrase}", "severity": phrase, "state": "open", "first_seen_at": "2026-12-25T06:00:00Z", "summary": f"failed {phrase}.service"}),
                        make_search_obj("finding", "watch-pos-det", {**poison, "detector": f"watch:{phrase}", "severity": "act", "state": "open", "first_seen_at": "2026-12-25T06:00:00Z", "summary": f"failed alpha-{phrase}.service"}),
                        make_search_obj("finding", "watch-sev", {**poison, "detector": "watch:host", "severity": phrase, "state": "open", "first_seen_at": "2026-12-25T06:00:00Z", "summary": f"failed {phrase}.service"}),
                        make_search_obj("finding", "watch-non", {**poison, "detector": f"Aa {phrase}", "severity": "urgent", "state": "open", "first_seen_at": "2026-12-25T06:00:00Z", "summary": f"failed {phrase}.service"}),
                        make_search_obj("finding", "watch-services-pos", {**poison, "detector": "watch:services", "severity": "act", "state": "open", "first_seen_at": "2026-12-25T06:00:00Z", "summary": f"failed {phrase}.service"}),
                    ],
                }

            if name in ("ont_get", "all"):
                ont_data.setdefault("log_applied_rows", [])
                ont_data.setdefault("get", {})
                for idx, (ot, pns, _fa, cfs) in enumerate(mod.GET_SPECS):
                    gk = f"g-{ot}"
                    ont_data["log_applied_rows"].append(
                        make_ont_log_row(f"g-{idx}", f"2026-12-25T07:{idx:02d}:00Z", get_triggers[ot], parameters={**poison, pns[0]: make_obj_ref(ot, gk)})
                    )
                    fields = {**poison, **{fn: phrase for fn in cfs}}
                    ont_data["get"][f"{ot}:{gk}"] = make_get_obj(ot, gk, fields)
                    if "repository" in cfs:
                        gk2 = f"g2-{ot}"
                        ont_data["log_applied_rows"].append(
                            make_ont_log_row(f"g2-{idx}", f"2026-12-25T07:{idx + 30:02d}:00Z", get_triggers[ot], parameters={**poison, pns[0]: make_obj_ref(ot, gk2)})
                        )
                        ont_data["get"][f"{ot}:{gk2}"] = make_get_obj(ot, gk2, {**fields, "repository": f"owner/{phrase}"})

            if name in ("herdr", "all"):
                self.set_herdr_fixture(
                    {
                        "payload": {
                            "result": {
                                "agents": [
                                    make_herdr_agent(phrase, f"lead-{phrase}", state=phrase, cwd=f"/root/workspace/work/{phrase}/sub"),
                                    make_herdr_agent("s-pos", f"lead-{phrase}", state=phrase, cwd=f"/root/workspace/work/{phrase}/sub"),
                                    make_herdr_agent("s-pos-2", phrase, state=phrase, cwd=f"/root/workspace/work/{phrase}/sub"),
                                ]
                            }
                        }
                    }
                )

            if name in ("systemctl", "all"):
                self.set_systemctl_fixture({"result": phrase})

            if name in ("git", "all"):
                ont_data.setdefault("log_applied_rows", []).append(
                    make_ont_log_row(
                        "cm-git",
                        "2026-12-25T07:50:00Z",
                        "close_merge",
                        parameters={**poison, "merge": make_obj_ref("merge", "m-git"), "outcome": "landed", "merged_commit": MERGED_COMMIT_OK},
                    )
                )
                ont_data.setdefault("get", {})["merge:m-git"] = make_get_obj("merge", "m-git", {**poison, "repository": "owner/lifecycle-platform"})
                self.set_git_fixture({"commits": {MERGED_COMMIT_OK: {"files": [f"specs/{phrase}.md", phrase]}}})

            if name in ("files", "all"):
                for dn in (phrase, "ws-pos"):
                    d = self.fs_root / "root/workspace/work" / dn
                    write_timed(d / f"DESIGN {phrase}.md")
                    write_timed(d / f"PLAN {phrase}.md")
                    write_timed(d / f"orders/PLAN {phrase}.md")
                    write_timed(d / f"review/{phrase}.md")
                    write_timed(d / f"reviews/{phrase}.md")
                    write_timed(d / f"research/use-{phrase}/note.md")
                    write_timed(d / "interview/r1.json", "{}")
                    write_timed(d / f"interview/r1.given-{phrase}")
                    write_timed(d / "interview/r1.link.md")
                ont_data.setdefault("search", {}).setdefault("intent", []).extend(
                    [
                        make_search_obj("intent", "w-file", {**poison, "status": "confirmed", "directory": "/root/workspace/work/ws-pos"}),
                        make_search_obj("intent", "w-file-bad", {**poison, "status": "confirmed", "directory": f"/root/workspace/work/{phrase}"}),
                    ]
                )

            if name in ("host", "all"):
                self._write_host_file("proc/meminfo", f"MemTotal:        {phrase} kB\nMemAvailable:    {phrase} kB\nNote: {phrase}\n")
                self._write_host_file(
                    "var/lib/agent-platform/measure/disk.jsonl",
                    json.dumps({"at": phrase, "fs": {"free_bytes": phrase}, "note": phrase}) + "\n"
                    + json.dumps({"at": "2026-12-25T12:00:00Z", "fs": {"free_bytes": 123456789}, "note": phrase}) + "\n",
                )
                self._write_host_file("var/lib/agent-platform/pc-memory/windows.json", json.dumps({"at": phrase, "free_mb": phrase, "note": phrase}) + "\n")
                self._write_host_file("var/lib/agent-platform/cloud-usage.json", json.dumps({"open_start": phrase, "month_seconds": phrase, "note": phrase}) + "\n")
                self._write_host_file(
                    "etc/agent-platform/policy.json",
                    json.dumps({"hosts": {"pc": {"windows": {"target": phrase, "min_free_mb": phrase}}, "cloud": {"monthly_hours": phrase}}, "note": phrase}) + "\n",
                )
                self._write_host_file("var/lib/agent-platform/cloud-cost/watch.log", json.dumps({"at": phrase, "used_pct": phrase, "usd": phrase, "note": phrase}) + "\n")

            self.set_ont_fixture(ont_data)

        for src_name in ("ont_log", "ont_heads", "ont_get", "herdr", "systemctl", "git", "files", "host", "all"):
            with self.subTest(source=src_name):
                st = self.root / f"state-pos-{src_name}"
                out = self.root / f"out-pos-{src_name}.json"
                install_source(src_name)
                c_res, c_inp = self.collect(state=st)
                self.assertEqual(c_res.returncode, 0, f"collect failed for {src_name}")
                assert c_inp is not None
                if src_name == "files":
                    self.assertTrue(any(f["directory"] == "ws-pos" for f in c_inp["files"]))
                    self.assertTrue(any(r["directory"] == "ws-pos" for r in c_inp["rounds"]))
                r_res = self.run_cli(["run", "--state", str(st), "--out", str(out), "--now", READ_AT])
                self.assertEqual(r_res.returncode, 0, f"run failed for {src_name}")
                rec_raw = out.read_text(encoding="utf-8")
                rec = json.loads(rec_raw)
                self.assertNotIn(phrase, c_res.stdout, f"phrase leaked into collect for {src_name}")
                self.assertNotIn(phrase, rec_raw, f"phrase leaked into record for {src_name}")
                self.assertNotIn("rq-ab-1T2-pos", c_res.stdout)
                self.assertNotIn("rq-ab-1T2-pos", rec_raw)
                for f in c_inp["findings"] or []:
                    self.assertNotIn("detector", f)
                bad: list[str] = []
                walk("collect", c_inp, "$", bad)
                walk("record.json", rec, "$", bad)
                for p in sorted(st.iterdir()):
                    if p.is_file() and p.name != "lock":
                        raw = p.read_text(encoding="utf-8")
                        self.assertNotIn(phrase, raw, f"phrase leaked into {p.name} for {src_name}")
                        self.assertNotIn("rq-ab-1T2-pos", raw, f"request id leaked into {p.name}")
                        walk(p.name, json.loads(raw), "$", bad)
                self.assertEqual(bad, [], f"disallowed strings for {src_name}: {bad}")

    # spec: specs/ap/observatory.md#R9
    def test_collect_spec_git_diff_and_ignored_dirs(self) -> None:
        ws = self.fs_root / "root/workspace/work/ws-1"
        (ws / "interview").mkdir(parents=True)
        note = ws / "interview/notes.md"
        note.write_text("x", encoding="utf-8")
        self._set_mtime(note)
        for ignored in ("wt", "node_modules", ".git", "__pycache__", "target", "real"):
            d = ws / ignored / "interview"
            d.mkdir(parents=True)
            skip = d / "skip.md"
            skip.write_text("x", encoding="utf-8")
            self._set_mtime(skip)
        c_spec = "b1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
        c_code = "c1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
        c_miss = "d1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
        self.set_git_fixture(
            {
                "commits": {
                    c_spec: {"files": ["specs/ap/observatory.md"]},
                    c_code: {"files": ["scripts/foo.py"]},
                    c_miss: {"fail": True},
                }
            }
        )
        self.set_ont_fixture(
            {
                "log_applied_rows": [
                    make_ont_log_row("m1", "2026-12-25T10:00:00Z", "close_merge", parameters={"merge": make_obj_ref("merge", "ms"), "outcome": "landed", "merged_commit": c_spec}),
                    make_ont_log_row("m2", "2026-12-25T10:01:00Z", "close_merge", parameters={"merge": make_obj_ref("merge", "mc"), "outcome": "landed", "merged_commit": c_code}),
                    make_ont_log_row("m3", "2026-12-25T10:02:00Z", "close_merge", parameters={"merge": make_obj_ref("merge", "mm"), "outcome": "landed", "merged_commit": c_miss}),
                ],
                "search": {
                    "intent": [
                        make_search_obj("intent", "w1", {"status": "confirmed", "directory": "/root/workspace/work/ws-1"})
                    ]
                },
                "get": {
                    "merge:ms": make_get_obj("merge", "ms", {"repository": "owner/lifecycle-platform"}),
                    "merge:mc": make_get_obj("merge", "mc", {"repository": "owner/lifecycle-platform"}),
                    "merge:mm": make_get_obj("merge", "mm", {"repository": "owner/lifecycle-platform"}),
                },
            }
        )
        res, inp = self.collect()
        self.assertEqual(res.returncode, 0, res.stderr)
        assert inp is not None
        self.assertEqual(inp["specs"], ["ms"])
        interview_files = [f for f in inp["files"] if f["directory"] == "ws-1" and f["station"] == "interview"]
        self.assertEqual(len(interview_files), 1)
        self.assertEqual(interview_files[0]["n"], 1)

    # spec: specs/ap/observatory.md#R5
    def test_collect_intent_directory_pane_fallback(self) -> None:
        for d in ("ws-uniq", "ws-dup", "ws-store", "ws-nonexact"):
            p = self.fs_root / f"root/workspace/work/{d}/interview"
            p.mkdir(parents=True)
            note = p / "notes.md"
            note.write_text("x", encoding="utf-8")
            self._set_mtime(note)
        self.set_ont_fixture(
            {
                "search": {
                    "intent": [
                        make_search_obj("intent", "i-uniq", {"status": "confirmed", "lead_session": "s-uniq"}),
                        make_search_obj("intent", "i-dup1", {"status": "confirmed", "lead_session": "s-dup1"}),
                        make_search_obj("intent", "i-dup2", {"status": "confirmed", "lead_session": "s-dup2"}),
                        make_search_obj("intent", "i-store", {"status": "confirmed", "directory": "/root/workspace/work/ws-store"}),
                        make_search_obj("intent", "i-clash", {"status": "confirmed", "lead_session": "s-clash"}),
                        make_search_obj("intent", "i-nonexact", {"status": "confirmed", "lead_session": "s-nonexact", "directory": "/root/workspace/work/ws-sub/nested"}),
                    ]
                }
            }
        )
        self.set_herdr_fixture(
            {
                "payload": {
                    "result": {
                        "agents": [
                            make_herdr_agent("s-uniq", "lead-u-1", cwd="/root/workspace/work/ws-uniq/wt/a"),
                            make_herdr_agent("s-dup1", "lead-d-1", cwd="/root/workspace/work/ws-dup"),
                            make_herdr_agent("s-dup2", "lead-d-2", cwd="/root/workspace/work/ws-dup"),
                            make_herdr_agent("s-clash", "lead-c-1", cwd="/root/workspace/work/ws-store"),
                            make_herdr_agent("s-nonexact", "lead-n-1", cwd="/root/workspace/work/ws-nonexact"),
                        ]
                    }
                }
            }
        )
        res, inp = self.collect()
        self.assertEqual(res.returncode, 0, res.stderr)
        assert inp is not None
        by_key = {it["key"]: it["directory"] for it in inp["intents"]}
        self.assertEqual(by_key["i-uniq"], "ws-uniq")
        self.assertIsNone(by_key["i-dup1"])
        self.assertIsNone(by_key["i-dup2"])
        self.assertEqual(by_key["i-store"], "ws-store")
        self.assertIsNone(by_key["i-clash"])
        self.assertIsNone(by_key["i-nonexact"])
        walked_dirs = sorted({f["directory"] for f in inp["files"]})
        self.assertEqual(walked_dirs, ["ws-store", "ws-uniq"])

    # spec: specs/ap/observatory.md#R6
    def test_collect_second_run_call_budget_and_persistent_get_cache(self) -> None:
        r_run = make_ont_log_row(
            "cr-1",
            "2026-12-25T12:00:00Z",
            "close_run",
            parameters={"run": make_obj_ref("run", "run-miss")},
        )
        r_req = make_ont_log_row(
            "rt-1",
            "2026-12-25T12:01:00Z",
            "route_request",
            parameters={"request": make_obj_ref("request", "req-miss"), "subject": make_obj_ref("intent", "w1")},
        )
        r_inst = make_ont_log_row(
            "ci-1",
            "2026-12-25T12:02:00Z",
            "close_install",
            parameters={"install": make_obj_ref("install", "inst-miss"), "outcome": "installed"},
        )
        empty_tail = [{"rows": [], "continuation": f"p:{i}"} for i in range(2, 7)]
        self.set_ont_fixture(
            {
                "log_applied_pages": [{"rows": [r_inst, r_req, r_run], "continuation": "p:1"}] + empty_tail,
                "log_refused_pages": [{"rows": [], "continuation": f"p:{i}"} for i in range(1, 7)],
                "get": {
                    "run:run-miss": make_get_obj("run", "run-miss", {"intent": make_obj_ref("intent", "w1"), "role": "implementer", "model": "opus"}),
                    "request:req-miss": make_get_obj("request", "req-miss", {"said_at": "2026-12-25T10:00:00Z"}),
                },
            }
        )
        res1, inp1 = self.collect()
        self.assertEqual(res1.returncode, 0, res1.stderr)
        assert inp1 is not None
        calls1 = self.read_calls("ont")
        log_app1 = [c for c in calls1 if c["argv"][0] == "log" and c["body"].get("outcome") != "refused"]
        log_ref1 = [c for c in calls1 if c["argv"][0] == "log" and c["body"].get("outcome") == "refused"]
        search1 = [c for c in calls1 if c["argv"][0] == "search"]
        get1 = [f"{c['body']['id']['object_type']}:{c['body']['id']['native_key']}" for c in calls1 if c["argv"][0] == "get"]
        self.assertEqual(len(log_app1), 2)
        self.assertEqual(len(log_ref1), 2)
        self.assertEqual(len(search1), 4)
        self.assertEqual(sorted(get1), ["install:inst-miss", "run:run-miss"])
        rows1 = {r["id"]: r for r in inp1["log"]}
        self.assertEqual(rows1["cr-1"]["p"].get("intent"), "w1")

        # Second run with same overlapping page: 0 ont get calls, stops on empty pages.
        (self.fixtures / "ont-calls.jsonl").unlink(missing_ok=True)
        res2, inp2 = self.collect()
        self.assertEqual(res2.returncode, 0, res2.stderr)
        assert inp2 is not None
        calls2 = self.read_calls("ont")
        log_app2 = [c for c in calls2 if c["argv"][0] == "log" and c["body"].get("outcome") != "refused"]
        log_ref2 = [c for c in calls2 if c["argv"][0] == "log" and c["body"].get("outcome") == "refused"]
        search2 = [c for c in calls2 if c["argv"][0] == "search"]
        get2 = [c for c in calls2 if c["argv"][0] == "get"]
        self.assertEqual(len(log_app2), 2)
        self.assertEqual(len(log_ref2), 2)
        self.assertEqual(len(search2), 4)
        self.assertEqual(get2, [])
        rows2 = {r["id"]: r for r in inp2["log"]}
        self.assertEqual(rows2["cr-1"]["p"].get("intent"), "w1")

        # Third run with no applied rows: applied stops at 1st empty page (1 call).
        (self.fixtures / "ont-calls.jsonl").unlink(missing_ok=True)
        self.set_ont_fixture(
            {
                "log_applied_pages": [{"rows": [], "continuation": f"p:{i}"} for i in range(1, 6)],
                "log_refused_pages": [{"rows": [], "continuation": f"p:{i}"} for i in range(1, 6)],
            }
        )
        res3, _ = self.collect()
        self.assertEqual(res3.returncode, 0, res3.stderr)
        calls3 = self.read_calls("ont")
        self.assertEqual(len([c for c in calls3 if c["argv"][0] == "log" and c["body"].get("outcome") != "refused"]), 1)
        self.assertEqual(len([c for c in calls3 if c["argv"][0] == "log" and c["body"].get("outcome") == "refused"]), 2)
        self.assertEqual(len([c for c in calls3 if c["argv"][0] == "search"]), 4)
        self.assertEqual([c for c in calls3 if c["argv"][0] == "get"], [])


class TestProjectWindowStationsWorks(ObservatoryTestBase):
    # spec: specs/ap/observatory.md#R8
    def test_window_floor_and_inclusive_bounds(self) -> None:
        # Before 14 days after floor -> clamps to WINDOW_FLOOR.
        inp_early = make_inputs(
            read_at="2026-12-26T04:00:00Z",
            intents=[make_intent("w1")],
            log=[
                make_log_row("b1", at_offset(WINDOW_FLOOR, seconds=-1), "add_criterion", keys={"criterion": "c0"}, p={"intent": "w1"}),
                make_log_row("i1", WINDOW_FLOOR, "add_criterion", keys={"criterion": "c1"}, p={"intent": "w1"}),
                make_log_row("i2", "2026-12-26T04:00:00Z", "add_criterion", keys={"criterion": "c2"}, p={"intent": "w1"}),
                make_log_row("a1", "2026-12-26T04:00:01Z", "add_criterion", keys={"criterion": "c3"}, p={"intent": "w1"}),
                make_log_row("r1", "2026-12-25T12:00:00Z", "draft_intent", outcome="refused"),
            ],
        )
        _, rec = self.project(inp_early)
        self.assertEqual(rec["window"], {"from": WINDOW_FLOOR, "to": "2026-12-26T04:00:00Z"})
        self.assertEqual(len(rec["events"]), 2)
        self.assertEqual(rec["works"][0]["criteria"], {"added": 2, "waived": 0})
        self.assertEqual(rec["totals"]["refused"], 1)

        # More than 14 days after floor -> 14 days back.
        inp_late = make_inputs(read_at="2027-01-20T00:00:00Z", sources=make_sources("2027-01-20T00:00:00Z"))
        _, rec_late = self.project(inp_late)
        self.assertEqual(rec_late["window"], {"from": "2027-01-06T00:00:00Z", "to": "2027-01-20T00:00:00Z"})

    # spec: specs/ap/observatory.md#R9
    def test_twelve_stations_grades_and_running(self) -> None:
        log = [
            make_log_row("no-intent", "2026-12-25T05:00:00Z", "record_decision"),
            make_log_row("d1", "2026-12-25T06:00:00Z", "name_design", p={"intent": "w1"}),
            make_log_row("rv-old", at_offset(READ_AT, hours=-4), "start_unit_review", keys={"review": "rv-old"}, p={"intent": "w1", "model": "helium", "repository": "o/r", "pull_request": 1}),
            make_log_row("rv-live", at_offset(READ_AT, hours=-1), "start_unit_review", keys={"review": "rv-live"}, p={"intent": "w1", "model": "neon", "repository": "o/r", "pull_request": 2}),
            make_log_row("rs-1", "2026-12-25T09:00:00Z", "record_session", keys={"run": "run-s"}, p={"intent": "w1", "role": "implementer", "model": "opus", "started_at": "2026-12-25T08:00:00Z", "ended_at": "2026-12-25T08:30:00Z"}),
            make_log_row("ru-lead", at_offset(READ_AT, hours=-1), "start_run", keys={"run": "run-l"}, p={"intent": "w1", "role": "lead", "model": "opus"}),
            make_log_row("ru-live", at_offset(READ_AT, hours=-1), "start_run", keys={"run": "run-w"}, p={"intent": "w1", "role": "implementer", "model": "helium"}),
            make_log_row("rm-spec", "2026-12-25T09:50:00Z", "request_merge", keys={"merge": "m-spec"}, p={"intent": "w1", "repository": "o/r", "pull_request": 5}),
            make_log_row("cm-1", "2026-12-25T10:00:00Z", "close_merge", p={"merge": "m-spec", "outcome": "landed"}),
            make_log_row("mi-1", "2026-12-25T11:00:00Z", "mark_merge_installed", p={"merge": "m-spec"}),
            make_log_row("use-1", "2026-12-25T12:00:00Z", "record_use", p={"unit": "u1", "intent": "w1"}),
        ]
        inputs = make_inputs(
            intents=[make_intent("w1", directory="ws-1")],
            log=log,
            specs=["m-spec"],
            files=[
                {"directory": "ws-1", "station": "interview", "n": 2, "last_at": "2026-12-25T04:00:00Z"},
                {"directory": "ws-1", "station": "design", "n": 3, "last_at": "2026-12-25T07:00:00Z"},
                {"directory": "ws-1", "station": "order", "n": 1, "last_at": "2026-12-25T07:30:00Z"},
                {"directory": "ws-1", "station": "check", "n": 5, "last_at": "2026-12-25T08:00:00Z"},
                {"directory": "ws-1", "station": "use", "n": 4, "last_at": "2026-12-25T13:00:00Z"},
            ],
        )
        _, rec = self.project(inputs)
        self.assertEqual(rec["stations"], list(STATIONS))
        st = dict(zip(STATIONS, rec["works"][0]["stations"]))
        self.assertEqual(st["interview"]["grade"], "file")
        self.assertEqual(st["design"]["grade"], "recorded")
        self.assertEqual(st["design"]["n"], 1)
        self.assertEqual(st["order"]["grade"], "file")
        self.assertEqual(st["build"]["running"], 1)
        self.assertEqual(st["build"]["n"], 2)
        self.assertEqual(st["check"]["grade"], "recorded")
        self.assertEqual(st["check"]["running"], 1)
        self.assertEqual(st["spec"]["grade"], "recorded")
        self.assertEqual(st["merge"]["grade"], "recorded")
        self.assertEqual(st["install"]["grade"], "recorded")
        self.assertEqual(st["use"]["grade"], "recorded")
        self.assertEqual(st["use"]["n"], 1)

    # spec: specs/ap/observatory.md#R9
    # spec: specs/ap/observatory.md#R13
    # spec: specs/ap/observatory.md#R23
    def test_request_superseded_after_counted_and_rerouted(self) -> None:
        inputs = make_inputs(
            intents=[make_intent("w1"), make_intent("w2")],
            log=[
                make_log_row("rr-sup", "2026-12-25T05:00:00Z", "record_request", keys={"request": "req-sup"}, p={"said_at": "2026-12-25T05:00:00Z"}),
                make_log_row("rt-sup", "2026-12-25T05:01:00Z", "route_request", p={"request": "req-sup", "subject": "w1"}),
                make_log_row("sup-1", "2026-12-25T05:02:00Z", "supersede_request", p={"request": "req-sup"}),
                make_log_row("rr-live", "2026-12-25T05:10:00Z", "record_request", keys={"request": "req-live"}, p={"said_at": "2026-12-25T05:10:00Z"}),
                make_log_row("rt-a", "2026-12-25T05:11:00Z", "route_request", p={"request": "req-live", "subject": "w1"}),
                make_log_row("rt-b", "2026-12-25T05:12:00Z", "route_request", p={"request": "req-live", "subject": "w2"}),
            ],
        )
        _, rec = self.project(inputs)
        works = {w["key"]: w for w in rec["works"]}
        self.assertNotIn("w1", works)
        self.assertEqual(dict(zip(STATIONS, works["w2"]["stations"]))["request"]["n"], 1)
        self.assertEqual(rec["totals"]["words"], 1)
        self.assertEqual([e["what"] for e in rec["events"]], ["words"])

    # spec: specs/ap/observatory.md#R9
    # spec: specs/ap/observatory.md#R13
    # spec: specs/ap/observatory.md#R23
    def test_request_supersede_chains_routing_aside_and_window(self) -> None:
        t_h0 = "2026-12-25T05:00:00Z"
        t_c0 = "2026-12-25T05:10:00Z"
        t_i0 = "2026-12-25T05:20:00Z"
        t_a0 = "2026-12-25T05:30:00Z"
        t_p0 = at_offset(WINDOW_FLOOR, seconds=-10)
        t_ps0 = at_offset(WINDOW_FLOOR, seconds=-5)
        t_u0 = "2026-12-25T05:40:00Z"
        t_n0 = "2026-12-25T05:50:00Z"
        inputs = make_inputs(
            intents=[
                make_intent("w-hook"),
                make_intent("w-chain"),
                make_intent("w-old"),
                make_intent("w-inherit"),
                make_intent("w-aside"),
                make_intent("w-pre"),
                make_intent("w-miss"),
            ],
            log=[
                # 1. Hook record, replaced, then routed.
                make_log_row("rr-h0", t_h0, "record_request", keys={"request": "req-h0"}, p={"said_at": t_h0}),
                make_log_row("sup-h1", "2026-12-25T05:01:00Z", "supersede_request", keys={"request": "req-h1"}, p={"request": "req-h0"}),
                make_log_row("rt-h1", "2026-12-25T05:02:00Z", "route_request", p={"request": "req-h1", "subject": "w-hook"}),
                # 2. Chain of two replacements, overriding routing on the first.
                make_log_row("rr-c0", t_c0, "record_request", keys={"request": "req-c0"}, p={"said_at": t_c0}),
                make_log_row("rt-c0", "2026-12-25T05:11:00Z", "route_request", p={"request": "req-c0", "subject": "w-old"}),
                make_log_row("sup-c1", "2026-12-25T05:12:00Z", "supersede_request", keys={"request": "req-c1"}, p={"request": "req-c0"}),
                make_log_row("sup-c2", "2026-12-25T05:13:00Z", "supersede_request", keys={"request": "req-c2"}, p={"request": "req-c1"}),
                make_log_row("rt-c2", "2026-12-25T05:14:00Z", "route_request", p={"request": "req-c2", "subject": "w-chain"}),
                # 3. Replaced after it was routed, with no routing of its own.
                make_log_row("rr-i0", t_i0, "record_request", keys={"request": "req-i0"}, p={"said_at": t_i0}),
                make_log_row("rt-i0", "2026-12-25T05:21:00Z", "route_request", p={"request": "req-i0", "subject": "w-inherit"}),
                make_log_row("sup-i1", "2026-12-25T05:22:00Z", "supersede_request", keys={"request": "req-i1"}, p={"request": "req-i0"}),
                # 4. Replaced and then set aside.
                make_log_row("rr-a0", t_a0, "record_request", keys={"request": "req-a0"}, p={"said_at": t_a0}),
                make_log_row("sup-a1", "2026-12-25T05:31:00Z", "supersede_request", keys={"request": "req-a1"}, p={"request": "req-a0"}),
                make_log_row("rt-a1", "2026-12-25T05:32:00Z", "route_request", p={"request": "req-a1", "subject": "w-aside"}),
                make_log_row("sa-a1", "2026-12-25T05:33:00Z", "set_request_aside", p={"request": "req-a1"}),
                # 5a. First record row lies before the window.
                make_log_row("rr-p0", t_p0, "record_request", keys={"request": "req-p0"}, p={"said_at": t_p0}),
                make_log_row("sup-p1", "2026-12-25T05:35:00Z", "supersede_request", keys={"request": "req-p1"}, p={"request": "req-p0"}),
                make_log_row("rt-p1", "2026-12-25T05:36:00Z", "route_request", p={"request": "req-p1", "subject": "w-pre"}),
                # 5b. First record said_at lies before the window.
                make_log_row("rr-ps0", "2026-12-25T05:37:00Z", "record_request", keys={"request": "req-ps0"}, p={"said_at": t_ps0}),
                make_log_row("sup-ps1", "2026-12-25T05:38:00Z", "supersede_request", keys={"request": "req-ps1"}, p={"request": "req-ps0"}),
                make_log_row("rt-ps1", "2026-12-25T05:39:00Z", "route_request", p={"request": "req-ps1", "subject": "w-pre"}),
                # 6. Replaced with no routing on either request (counts without work).
                make_log_row("rr-u0", t_u0, "record_request", keys={"request": "req-u0"}, p={"said_at": t_u0}),
                make_log_row("sup-u1", "2026-12-25T05:41:00Z", "supersede_request", keys={"request": "req-u1"}, p={"request": "req-u0"}),
                # 7. Replaced after routing to w-old, then routed to non-intent (subject omitted).
                make_log_row("rr-n0", t_n0, "record_request", keys={"request": "req-n0"}, p={"said_at": t_n0}),
                make_log_row("rt-n0", "2026-12-25T05:51:00Z", "route_request", p={"request": "req-n0", "subject": "w-old"}),
                make_log_row("sup-n1", "2026-12-25T05:52:00Z", "supersede_request", keys={"request": "req-n1"}, p={"request": "req-n0"}),
                make_log_row("rt-n1", "2026-12-25T05:53:00Z", "route_request", p={"request": "req-n1"}),
                # 8. Missing said_at on replaced request (counts nowhere).
                make_log_row("sup-m1", "2026-12-25T05:55:00Z", "supersede_request", keys={"request": "req-m1"}, p={"request": "req-m0"}),
                make_log_row("rt-m1", "2026-12-25T05:56:00Z", "route_request", p={"request": "req-m1", "subject": "w-miss"}),
            ],
        )
        _, rec = self.project(inputs)
        works = {w["key"]: w for w in rec["works"]}
        self.assertEqual(sorted(works), ["w-chain", "w-hook", "w-inherit"])
        for wk, exp_at in (("w-hook", t_h0), ("w-chain", t_c0), ("w-inherit", t_i0)):
            req_st = dict(zip(STATIONS, works[wk]["stations"]))["request"]
            self.assertEqual(req_st, {"grade": "recorded", "n": 1, "last_at": exp_at, "running": 0})
        self.assertEqual(
            [(e["what"], e["at"], rec["works"][e["work"]]["key"] if e["work"] is not None else None) for e in rec["events"]],
            [
                ("words", t_h0, "w-hook"),
                ("words", t_c0, "w-chain"),
                ("words", t_i0, "w-inherit"),
                ("words", t_u0, None),
                ("words", t_n0, None),
            ],
        )
        self.assertEqual(rec["totals"]["words"], 5)
        self.assertEqual(rec["totals"]["words_without_work"], 2)

    # spec: specs/ap/observatory.md#R5
    # spec: specs/ap/observatory.md#R9
    def test_collect_supersede_two_edits_projects_replaced_request(self) -> None:
        t0 = "2026-12-25T06:00:00Z"
        self.set_ont_fixture(
            {
                "log_applied_rows": [
                    make_ont_log_row(
                        "rr-1",
                        t0,
                        "record_request",
                        edits=[{"change": "initial", "id": make_obj_ref("request", "req-0")}],
                        parameters={"said_at": t0},
                    ),
                    make_ont_log_row(
                        "sup-1",
                        "2026-12-25T06:01:00Z",
                        "supersede_request",
                        edits=[
                            {"change": "update", "id": make_obj_ref("request", "req-0")},
                            {"change": "initial", "id": make_obj_ref("request", "req-1")},
                        ],
                        parameters={"request": make_obj_ref("request", "req-0")},
                    ),
                    make_ont_log_row(
                        "rt-1",
                        "2026-12-25T06:02:00Z",
                        "route_request",
                        edits=[{"change": "update", "id": make_obj_ref("request", "req-1")}],
                        parameters={
                            "request": make_obj_ref("request", "req-1"),
                            "subject": make_obj_ref("intent", "w1"),
                        },
                    ),
                ],
                "search": {"intent": [make_search_obj("intent", "w1", {"status": "confirmed"})]},
            }
        )
        res, inp = self.collect()
        self.assertEqual(res.returncode, 0, res.stderr)
        assert inp is not None
        rows = {r["id"]: r for r in inp["log"]}
        self.assertEqual(rows["sup-1"]["keys"], {"request": "req-1"})
        self.assertEqual(rows["sup-1"]["p"], {"request": "req-0"})
        _, rec = self.project(inp)
        self.assertEqual([w["key"] for w in rec["works"]], ["w1"])
        self.assertEqual(
            dict(zip(STATIONS, rec["works"][0]["stations"]))["request"],
            {"grade": "recorded", "n": 1, "last_at": t0, "running": 0},
        )
        self.assertEqual([(e["what"], e["at"]) for e in rec["events"]], [("words", t0)])
        self.assertEqual(rec["totals"]["words"], 1)
        self.assertEqual(rec["totals"]["words_without_work"], 0)

    # spec: specs/ap/observatory.md#R9
    # spec: specs/ap/observatory.md#R14
    def test_two_intents_with_one_directory(self) -> None:
        inputs = make_inputs(
            intents=[
                make_intent("w1", status="confirmed", directory="ws-shared"),
                make_intent("w2", status="draft", directory="ws-shared"),
            ],
            log=[
                make_log_row("a1", "2026-12-25T05:00:00Z", "amend_intent", p={"intent": "w1"}),
                make_log_row("a2", "2026-12-25T05:01:00Z", "amend_intent", p={"intent": "w2"}),
            ],
            files=[{"directory": "ws-shared", "station": "order", "n": 2, "last_at": "2026-12-25T06:00:00Z"}],
            rounds=[{"directory": "ws-shared", "round": 1, "given_at": "2026-12-25T07:00:00Z"}],
        )
        _, rec = self.project(inputs)
        for w in rec["works"]:
            st = dict(zip(STATIONS, w["stations"]))
            self.assertEqual(st["order"]["grade"], "none")
            self.assertEqual(st["order"]["n"], 0)
        self.assertEqual(len(rec["waits"]), 1)
        self.assertIsNone(rec["waits"][0]["work"])
        self.assertEqual(rec["waits"][0]["id"], "ws-shared-r1")

    # spec: specs/ap/observatory.md#R10
    def test_seventeen_works_keeps_sixteen_newest_sorted_by_key(self) -> None:
        intents = [make_intent(f"w-{i:02d}") for i in range(17)]
        log = [
            make_log_row(
                f"a-{i:02d}",
                at_offset("2026-12-25T02:00:00Z", minutes=i),
                "amend_intent",
                p={"intent": f"w-{i:02d}"},
            )
            for i in range(17)
        ]
        # w-00 is the oldest and must be dropped.
        inputs = make_inputs(intents=intents, log=log)
        _, rec = self.project(inputs)
        keys = [w["key"] for w in rec["works"]]
        self.assertEqual(len(keys), 16)
        self.assertNotIn("w-00", keys)
        self.assertEqual(keys, sorted(keys))
        dropped_events = [e for e in rec["events"] if e["at"] == "2026-12-25T02:00:00Z"]
        self.assertEqual(len(dropped_events), 1)
        self.assertIsNone(dropped_events[0]["work"])

        # Closed within 3 days stays even with no log row.
        later = at_offset(READ_AT, days=10)
        inp_closed = make_inputs(
            read_at=later,
            intents=[
                make_intent("w-recent", status="met", closed_at=at_offset(later, days=-2)),
                make_intent("w-old", status="met", closed_at=at_offset(later, days=-4)),
            ]
        )
        _, rec_closed = self.project(inp_closed)
        self.assertEqual([w["key"] for w in rec_closed["works"]], ["w-recent"])

    # spec: specs/ap/observatory.md#R12
    def test_now_tie_goes_to_later_station_and_request_is_fallback(self) -> None:
        same_at = "2026-12-25T10:00:00Z"
        inputs = make_inputs(
            intents=[make_intent("w-tie"), make_intent("w-req"), make_intent("w-file")],
            log=[
                make_log_row("s1", "2026-12-25T09:00:00Z", "start_run", keys={"run": "r1"}, p={"intent": "w-tie", "role": "implementer", "model": "helium"}),
                make_log_row("c1", same_at, "close_run", p={"run": "r1"}),
                make_log_row("s2", "2026-12-25T09:05:00Z", "start_unit_review", keys={"review": "rv1"}, p={"intent": "w-tie", "model": "opus", "repository": "o/r", "pull_request": 1}),
                make_log_row("c2", same_at, "close_unit_review", p={"review": "rv1", "verdict": "accept"}),
                make_log_row("rr", same_at, "record_request", keys={"request": "req1"}, p={"said_at": same_at}),
                make_log_row("rt", same_at, "route_request", p={"request": "req1", "subject": "w-req"}),
                make_log_row("wf", "2026-12-25T09:00:00Z", "amend_intent", p={"intent": "w-file"}),
            ],
            files=[{"directory": "ws-f", "station": "order", "n": 1, "last_at": "2026-12-25T11:00:00Z"}],
        )
        inputs["intents"][2]["directory"] = "ws-f"
        _, rec = self.project(inputs)
        works = {w["key"]: w for w in rec["works"]}
        self.assertEqual(works["w-tie"]["now"]["station"], "check")
        self.assertEqual(works["w-tie"]["now"]["what"], "review")
        self.assertEqual(works["w-req"]["now"]["station"], "request")
        self.assertEqual(works["w-req"]["now"]["what"], "words")
        self.assertEqual(works["w-file"]["now"]["grade"], "file")
        self.assertEqual(works["w-file"]["now"]["what"], "file")


class TestLeadsEventsWaits(ObservatoryTestBase):
    # spec: specs/ap/observatory.md#R11
    def test_lead_successor_session_numeric_sort_and_gone(self) -> None:
        inputs = make_inputs(
            intents=[
                make_intent("w-alpha", lead_session="s-old", directory="ws-alpha"),
                make_intent("w-gone", lead_session="s-gone"),
            ],
            names={"s-old": "lead-alpha-2", "s-new": "lead-alpha-10", "s-gone": "lead-zeta-3"},
            panes=[
                make_pane("s-old", "lead-alpha-2", state="idle", directory="ws-alpha"),
                make_pane("s-new", "lead-alpha-10", state="working", directory="ws-alpha"),
                make_pane("s-other", "worker-1", state="working", directory="ws-alpha"),
            ],
            log=[
                make_log_row("a1", "2026-12-25T05:00:00Z", "amend_intent", session="s-old", role="lead", p={"intent": "w-alpha"}),
                make_log_row("a2", "2026-12-25T06:00:00Z", "amend_intent", session="s-new", role="lead", p={"intent": "w-alpha"}),
                make_log_row("a3", "2026-12-25T07:00:00Z", "amend_intent", session="s-gone", role="lead", p={"intent": "w-gone"}),
                make_log_row("a4", "2026-12-25T08:00:00Z", "name_lead", session="s-extra", role="lead", p={"intent": "w-alpha", "session": "s-unnamed"}),
                make_log_row("a5", "2026-12-25T08:10:00Z", "amend_intent", session="s-unnamed", role="lead", p={"intent": "w-alpha"}),
            ],
        )
        _, rec = self.project(inputs)
        self.assertEqual([ld["role"] for ld in rec["leads"]], ["lead-alpha", "lead-zeta"])
        alpha = rec["leads"][0]
        zeta = rec["leads"][1]
        self.assertEqual(alpha["name"], "lead-alpha-10")
        self.assertEqual(alpha["state"], "working")
        self.assertEqual(alpha["acts"], 3)
        self.assertEqual(alpha["last_at"], "2026-12-25T08:10:00Z")
        self.assertEqual(zeta["name"], "lead-zeta-3")
        self.assertEqual(zeta["state"], "gone")
        self.assertEqual(zeta["acts"], 1)
        self.assertEqual(rec["works"][0]["leads"], [0])
        self.assertEqual(rec["works"][1]["leads"], [1])

    # spec: specs/ap/observatory.md#R13
    def test_events_end_without_start_model_repo_and_outcome(self) -> None:
        inputs = make_inputs(
            intents=[make_intent("w1")],
            log=[
                make_log_row("cr-orphan", "2026-12-25T05:00:00Z", "close_run", p={"run": "r-prev"}),
                make_log_row("cv-orphan", "2026-12-25T05:01:00Z", "close_unit_review", p={"review": "rv-prev", "verdict": "accept"}),
                make_log_row("aq-orphan", "2026-12-25T05:02:00Z", "answer_question", p={"question": "q-prev"}),
                make_log_row("cm-orphan", "2026-12-25T05:03:00Z", "close_merge", p={"merge": "m-prev", "outcome": "failed"}),
                make_log_row("mi-orphan", "2026-12-25T05:04:00Z", "mark_merge_installed", p={"merge": "m-prev"}),
                make_log_row("si-none", "2026-12-25T05:05:00Z", "start_install", p={"host": "local"}),
                make_log_row("ci-none", "2026-12-25T05:06:00Z", "close_install", p={"install": "in-1", "outcome": "installed"}),
                make_log_row("rv-bad", "2026-12-25T05:10:00Z", "start_unit_review", keys={"review": "rv-1"}, p={"intent": "w1", "model": "Gemini-4-Helium-High", "repository": "Owner/My-Repo", "pull_request": 42}),
                make_log_row("rv-bad-c", "2026-12-25T05:11:00Z", "close_unit_review", p={"review": "rv-1", "verdict": "nonsense_verdict"}),
                make_log_row("rm-1", "2026-12-25T05:12:00Z", "request_merge", keys={"merge": "m-2"}, p={"intent": "w1", "repository": "Owner/My-Repo", "pull_request": 42}),
                make_log_row("cm-2", "2026-12-25T05:13:00Z", "close_merge", p={"merge": "m-2", "outcome": "mystery_outcome"}),
            ],
        )
        _, rec = self.project(inputs)
        whats = [e["what"] for e in rec["events"]]
        self.assertEqual(whats, ["merge_closed", "installed", "review", "merge_asked", "merge_closed"])
        self.assertEqual(rec["events"][0]["outcome"], "check_failed")
        rev = rec["events"][2]
        self.assertEqual(rev["model"], "helium")
        self.assertEqual(rev["repo"], "my-repo")
        self.assertIsNone(rev["verdict"])
        self.assertEqual(rec["events"][4]["outcome"], "other")

    # spec: specs/ap/observatory.md#R13
    def test_third_review_round_and_no_pr_null(self) -> None:
        inputs = make_inputs(
            intents=[make_intent("w1")],
            log=[
                make_log_row("s1", "2026-12-25T05:00:00Z", "start_unit_review", keys={"review": "r1"}, p={"intent": "w1", "model": "opus", "repository": "org/repo", "pull_request": 11}),
                make_log_row("c1", "2026-12-25T05:01:00Z", "close_unit_review", p={"review": "r1", "verdict": "abandoned"}),
                make_log_row("s2", "2026-12-25T05:10:00Z", "start_unit_review", keys={"review": "r2"}, p={"intent": "w1", "model": "neon", "repository": "org/repo", "pull_request": 11}),
                make_log_row("c2", "2026-12-25T05:11:00Z", "close_unit_review", p={"review": "r2", "verdict": "repair"}),
                make_log_row("s3", "2026-12-25T05:20:00Z", "start_unit_review", keys={"review": "r3"}, p={"intent": "w1", "model": "sonnet", "repository": "org/repo", "pull_request": 11}),
                make_log_row("c3", "2026-12-25T05:21:00Z", "close_unit_review", p={"review": "r3", "verdict": "accept"}),
                make_log_row("s4", "2026-12-25T05:30:00Z", "start_unit_review", keys={"review": "r4"}, p={"intent": "w1", "model": "unknown-m", "repository": "org/repo"}),
            ],
        )
        _, rec = self.project(inputs)
        revs = [e for e in rec["events"] if e["what"] == "review"]
        self.assertEqual([e["round"] for e in revs], [1, 2, 3, None])
        self.assertEqual([e["verdict"] for e in revs], ["abandoned", "repair", "accept", None])
        self.assertEqual(revs[3]["model"], "other")

    # spec: specs/ap/observatory.md#R13
    def test_601_events_keeps_newest_600(self) -> None:
        base = parse_iso("2026-12-25T02:00:00Z")
        log = [
            make_log_row(f"d-{i:04d}", iso(base + dt.timedelta(seconds=i)), "record_decision", p={"intent": "w1"})
            for i in range(601)
        ]
        inputs = make_inputs(intents=[make_intent("w1")], log=log)
        _, rec = self.project(inputs)
        self.assertEqual(len(rec["events"]), 600)
        self.assertEqual(rec["events_left_out"], 1)
        self.assertEqual(rec["events"][0]["at"], iso(base + dt.timedelta(seconds=1)))
        self.assertEqual(rec["events"][-1]["at"], iso(base + dt.timedelta(seconds=600)))

    # spec: specs/ap/observatory.md#R14
    def test_questions_with_and_without_default_and_ordering(self) -> None:
        inputs = make_inputs(
            intents=[make_intent("w1", lead_session="s1")],
            names={"s1": "lead-a-1"},
            panes=[make_pane("s1", "lead-a-1")],
            questions=[
                make_question("q-def", qclass="decision", intent="w1", asked_at="2026-12-25T05:00:00Z", has_default=True),
                make_question("q-nodef-late", qclass="decision", intent="w1", asked_at="2026-12-25T04:00:00Z", due_at="2026-12-27T00:00:00Z", has_default=False),
                make_question("q-nodef-soon", qclass="parked_act", intent="w1", asked_at="2026-12-25T06:00:00Z", due_at="2026-12-26T12:00:00Z", has_default=False),
                make_question("q-remind-key", qclass="decision", intent="w1", asked_at="2026-12-25T03:00:00Z", has_default=False),
            ],
        )
        _, rec = self.project(inputs)
        by_id = {w["id"]: w for w in rec["waits"]}
        self.assertFalse(by_id["q-def"]["stops"])
        self.assertTrue(by_id["q-nodef-late"]["stops"])
        self.assertTrue(by_id["q-nodef-soon"]["stops"])
        self.assertEqual(by_id["q-nodef-soon"]["kind"], "act")
        self.assertEqual(by_id["q-remind-key"]["kind"], "reminder")
        self.assertFalse(by_id["q-remind-key"]["stops"])
        self.assertEqual([w["id"] for w in rec["waits"][:2]], ["q-nodef-soon", "q-nodef-late"])

    # spec: specs/ap/observatory.md#R14
    # spec: specs/ap/observatory.md#R15
    def test_interview_round_answered_by_later_answer_file(self) -> None:
        ws = self.fs_root / "root/workspace/work/ws-int"
        idir = ws / "interview"
        idir.mkdir(parents=True)
        (idir / "r1.json").write_text("{}", encoding="utf-8")
        (idir / "r1.link.md").write_text("link", encoding="utf-8")
        (idir / "r2-answer.json").write_text("{}", encoding="utf-8")

        self.set_ont_fixture(
            {
                "search": {
                    "intent": [
                        make_search_obj("intent", "w-int", {"status": "confirmed", "directory": "/root/workspace/work/ws-int"})
                    ],
                    "question": [
                        make_search_obj(
                            "question",
                            "q-open",
                            {
                                "state": "open",
                                "to": "user",
                                "class": "decision",
                                "intent": make_obj_ref("intent", "w-int"),
                                "asked_at": "2026-12-25T05:00:00Z",
                            },
                        )
                    ],
                }
            }
        )
        res, inp = self.collect()
        self.assertEqual(res.returncode, 0, res.stderr)
        assert inp is not None
        self.assertEqual(inp["rounds"], [])
        _, rec = self.project(inp)
        self.assertEqual([w["id"] for w in rec["waits"]], ["q-open"])

        # After question is answered, next project has no waits.
        inp_done = copy.deepcopy(inp)
        inp_done["questions"] = []
        _, rec_done = self.project(inp_done)
        self.assertEqual(rec_done["waits"], [])

        # A round that still waits (including before window) is found by collect.
        ws2 = self.fs_root / "root/workspace/work/ws-wait"
        idir2 = ws2 / "interview"
        idir2.mkdir(parents=True)
        (idir2 / "r1.json").write_text("{}", encoding="utf-8")
        l1 = idir2 / "r1.link.md"
        l1.write_text("link", encoding="utf-8")
        self._set_mtime(l1, at_offset(WINDOW_FLOOR, hours=-5))
        (idir2 / "r2.json").write_text("{}", encoding="utf-8")
        g_old = idir2 / "r2.given-a.md"
        g_new = idir2 / "r2.given-b.md"
        g_old.write_text("a", encoding="utf-8")
        g_new.write_text("b", encoding="utf-8")
        self._set_mtime(g_old, at_offset(WINDOW_FLOOR, hours=-3))
        self._set_mtime(g_new, at_offset(WINDOW_FLOOR, hours=-1))
        self.set_ont_fixture(
            {
                "search": {
                    "intent": [
                        make_search_obj("intent", "w-wait", {"status": "confirmed", "directory": "/root/workspace/work/ws-wait"})
                    ]
                }
            }
        )
        res_w, inp_w = self.collect()
        self.assertEqual(res_w.returncode, 0, res_w.stderr)
        assert inp_w is not None
        self.assertEqual(
            inp_w["rounds"],
            [{"directory": "ws-wait", "round": 2, "given_at": at_offset(WINDOW_FLOOR, hours=-3)}],
        )
        _, rec_w = self.project(inp_w)
        self.assertEqual(len(rec_w["waits"]), 1)
        self.assertEqual(rec_w["waits"][0]["id"], "w-wait-r2")
        self.assertEqual(rec_w["waits"][0]["kind"], "interview")
        self.assertEqual(rec_w["waits"][0]["round"], 2)
        self.assertTrue(rec_w["waits"][0]["stops"])
        self.assertEqual(rec_w["waits"][0]["since"], at_offset(WINDOW_FLOOR, hours=-3))


class TestHostsGateAlertsTotalsLimits(ObservatoryTestBase):
    # spec: specs/ap/observatory.md#R16
    def test_server_truncation_and_disk_series_cap_30(self) -> None:
        base = parse_iso("2026-12-25T02:00:00Z")
        series = [
            {"at": iso(base + dt.timedelta(minutes=i)), "free_bytes": 15_990_000_000}
            for i in range(31)
        ]
        inputs = make_inputs(
            host=make_host(
                server={
                    "disk_free_bytes": 15_990_000_000,
                    "memory_free_kb": 2047,
                    "memory_total_kb": 4097,
                    "disk_series": series,
                }
            )
        )
        _, rec = self.project(inputs)
        srv = rec["hosts"]["server"]
        self.assertEqual(srv["disk_free_gb"], 15.9)
        self.assertEqual(srv["disk_line_gb"], 15)
        self.assertEqual(srv["memory_free_mb"], 1)
        self.assertEqual(srv["memory_total_mb"], 4)
        self.assertEqual(len(srv["disk_series"]), 30)
        self.assertEqual(srv["disk_series"][0]["at"], iso(base + dt.timedelta(minutes=1)))
        self.assertEqual(srv["disk_series"][-1]["at"], iso(base + dt.timedelta(minutes=30)))

    # spec: specs/ap/observatory.md#R17
    def test_pc_16_minutes_old_and_cloud_truncation(self) -> None:
        inputs = make_inputs(
            host=make_host(
                pc={"free_mb": 4096, "at": at_offset(READ_AT, minutes=-16), "line_mb": 2048},
                cloud={"open_start": "2026-12-26T02:00:00Z", "month_seconds": 3959, "hours_line": 100},
            )
        )
        _, rec = self.project(inputs)
        pc = rec["hosts"]["pc"]
        self.assertIsNone(pc["memory_free_mb"])
        self.assertEqual(pc["measured_at"], at_offset(READ_AT, minutes=-16))
        self.assertEqual(pc["memory_line_mb"], 2048)
        cloud = rec["hosts"]["cloud"]
        self.assertTrue(cloud["on"])
        self.assertEqual(cloud["since"], "2026-12-26T02:00:00Z")
        self.assertEqual(cloud["hours_month"], 1.0)
        self.assertEqual(cloud["hours_line"], 100)

        inp_fresh = make_inputs(
            host=make_host(
                pc={"free_mb": 4096, "at": at_offset(READ_AT, minutes=-14), "line_mb": 2048},
                cloud={"open_start": None, "month_seconds": 3599, "hours_line": 100},
            )
        )
        _, rec_fresh = self.project(inp_fresh)
        self.assertEqual(rec_fresh["hosts"]["pc"]["memory_free_mb"], 4096)
        self.assertFalse(rec_fresh["hosts"]["cloud"]["on"])
        self.assertIsNone(rec_fresh["hosts"]["cloud"]["since"])
        self.assertEqual(rec_fresh["hosts"]["cloud"]["hours_month"], 0.9)

    # spec: specs/ap/observatory.md#R18
    def test_gate_held_stale_open_over_90_and_service(self) -> None:
        # Held overrides open, over-90, and stale.
        _, rec_held = self.project(
            make_inputs(
                holds=[{"type": "host", "key": "cloud"}],
                host=make_host(gate={"used_pct": 95.0, "at": at_offset(READ_AT, hours=-3), "result": "success"}),
            )
        )
        self.assertEqual(rec_held["gate"]["state"], "closed")
        self.assertTrue(rec_held["gate"]["stale"])
        self.assertEqual(rec_held["gate"]["service"], "ok")
        self.assertEqual(rec_held["gate"]["closes_at_pct"], 90)

        # Stale (>2h).
        _, rec_stale = self.project(
            make_inputs(host=make_host(gate={"used_pct": 20.0, "at": at_offset(READ_AT, hours=-2, seconds=-1), "result": "exit-code"}))
        )
        self.assertEqual(rec_stale["gate"]["state"], "unknown")
        self.assertTrue(rec_stale["gate"]["stale"])
        self.assertEqual(rec_stale["gate"]["service"], "failed")

        # Fresh >= 90 -> unknown, not stale.
        _, rec_90 = self.project(
            make_inputs(host=make_host(gate={"used_pct": 90.0, "at": at_offset(READ_AT, minutes=-5), "result": None}))
        )
        self.assertEqual(rec_90["gate"]["state"], "unknown")
        self.assertFalse(rec_90["gate"]["stale"])
        self.assertEqual(rec_90["gate"]["service"], "unknown")

        # Open.
        _, rec_open = self.project(
            make_inputs(host=make_host(gate={"used_pct": 55.0, "at": at_offset(READ_AT, minutes=-5), "result": "success"}))
        )
        self.assertEqual(rec_open["gate"]["state"], "open")
        self.assertFalse(rec_open["gate"]["stale"])

    # spec: specs/ap/observatory.md#R19
    def test_alerts_failed_service_github_and_null_hosts(self) -> None:
        inputs = make_inputs(
            findings=[
                make_finding("watch-services-1", detector="watch_services", severity="urgent", first_seen_at="2026-12-25T05:00:00Z", unit="alpha.service"),
                make_finding("watch-services-2", detector="watch_services", severity="act", first_seen_at="2026-12-25T04:00:00Z", unit="alpha.service"),
                make_finding("watch-services-3", detector="watch_services", severity="act", first_seen_at="2026-12-25T06:00:00Z", unit="worker@1.service"),
                make_finding("watch-storage-1", detector="watch_storage", severity="info", first_seen_at="2026-12-25T01:00:00Z"),
                make_finding("watch-mystery-1", detector="watch_mystery", severity="act", first_seen_at="2026-12-25T03:00:00Z"),
                make_finding("watch-bypass-1", detector="watch_bypass", severity="act", first_seen_at="2026-12-25T02:00:00Z"),
                make_finding("bypass-2", detector="watch_bypass", severity="urgent", first_seen_at="2026-12-25T01:00:00Z"),
                make_finding("watch-github-1", detector="watch_github", severity="act", first_seen_at="2026-12-25T07:00:00Z"),
            ]
        )
        _, rec = self.project(inputs)
        alerts = rec["alerts"]
        self.assertIsNone(alerts["pc"])
        self.assertIsNone(alerts["cloud"])
        self.assertEqual(
            alerts["server"],
            [
                {"code": "services", "unit": "alpha.service", "n": 2, "since": "2026-12-25T04:00:00Z"},
                {"code": "other", "unit": None, "n": 1, "since": "2026-12-25T03:00:00Z"},
                {"code": "services", "unit": "worker@1.service", "n": 1, "since": "2026-12-25T06:00:00Z"},
            ],
        )
        self.assertEqual(
            alerts["github"],
            [
                {"code": "bypass", "unit": None, "n": 2, "since": "2026-12-25T01:00:00Z"},
                {"code": "other", "unit": None, "n": 1, "since": "2026-12-25T07:00:00Z"},
            ],
        )

    # spec: specs/ap/observatory.md#R21
    def test_failed_source_for_each_of_nine(self) -> None:
        def src_map(rec: dict) -> dict[str, dict]:
            return {s["id"]: s for s in rec["sources"]}

        # 1. store_log with no kept rows -> run exits 1.
        self.set_ont_fixture({"log_fail": True})
        res = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
        self.assertEqual(res.returncode, 1)

        # Prime good state for fallback checks (store_log, store_heads, panes).
        self._install_fakes()
        self.set_ont_fixture(
            {
                "log_applied_rows": [
                    make_ont_log_row("a1", "2026-12-25T10:00:00Z", "amend_intent", parameters={"intent": make_obj_ref("intent", "w1")})
                ],
                "search": {"intent": [make_search_obj("intent", "w1", {"status": "confirmed"})]},
            }
        )
        self.set_herdr_fixture({"payload": {"result": {"agents": [make_herdr_agent("s1", "lead-a-1", state="working", cwd="/tmp")]}}})
        res_ok = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
        self.assertEqual(res_ok.returncode, 0, res_ok.stderr)

        # 1b. store_log fails with kept rows -> ok false, still written (keep search returning w1 and herdr returning lead-a-1).
        primed_search = {"intent": [make_search_obj("intent", "w1", {"status": "confirmed"})]}
        primed_herdr = {"payload": {"result": {"agents": [make_herdr_agent("s1", "lead-a-1", state="working", cwd="/tmp")]}}}
        self.set_ont_fixture({"log_fail": True, "search": primed_search})
        self.set_herdr_fixture(primed_herdr)
        res_sl = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
        self.assertEqual(res_sl.returncode, 0, res_sl.stderr)
        rec = json.loads(self.out.read_text(encoding="utf-8"))
        self.assertFalse(src_map(rec)["store_log"]["ok"])
        self.assertEqual([w["key"] for w in rec["works"]], ["w1"])

        # 2. store_heads fails -> ok false, last good list kept.
        self.set_ont_fixture({"search_fail": ["intent", "question", "hold"]})
        self.set_herdr_fixture(primed_herdr)
        res_sh = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
        self.assertEqual(res_sh.returncode, 0, res_sh.stderr)
        rec_sh = json.loads(self.out.read_text(encoding="utf-8"))
        self.assertFalse(src_map(rec_sh)["store_heads"]["ok"])
        self.assertEqual([w["key"] for w in rec_sh["works"]], ["w1"])

        # 3. panes fails -> ok false, last good list kept.
        self.set_ont_fixture({"search": primed_search})
        self.set_herdr_fixture({"fail": True})
        res_p = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
        self.assertEqual(res_p.returncode, 0, res_p.stderr)
        rec_p = json.loads(self.out.read_text(encoding="utf-8"))
        self.assertFalse(src_map(rec_p)["panes"]["ok"])
        self.assertEqual([ld["name"] for ld in rec_p["leads"]], ["lead-a-1"])

        # 4. files fails -> replace work dir with a regular file (fails even as root).
        self.set_ont_fixture({"search": primed_search})
        self.set_herdr_fixture(primed_herdr)
        work_dir = self.fs_root / "root/workspace/work"
        backup_dir = self.root / "work-backup"
        work_dir.rename(backup_dir)
        work_dir.write_text("not a dir", encoding="utf-8")
        try:
            res_f = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
            self.assertEqual(res_f.returncode, 0, res_f.stderr)
            self.assertFalse(src_map(json.loads(self.out.read_text(encoding="utf-8")))["files"]["ok"])
        finally:
            work_dir.unlink()
            backup_dir.rename(work_dir)

        # 5a. server fails when meminfo is broken (disk series valid).
        self.set_ont_fixture({"search": primed_search})
        self.set_herdr_fixture(primed_herdr)
        self._install_default_host()
        (self.fs_root / "proc/meminfo").unlink()
        res_s1 = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
        self.assertEqual(res_s1.returncode, 0, res_s1.stderr)
        rec_s1 = json.loads(self.out.read_text(encoding="utf-8"))
        self.assertFalse(src_map(rec_s1)["server"]["ok"])
        self.assertIsNone(rec_s1["hosts"]["server"]["memory_free_mb"])
        self.assertIsNone(rec_s1["hosts"]["server"]["memory_total_mb"])

        # 5b. server fails when disk series has no readable line (meminfo valid).
        self._install_default_host()
        (self.fs_root / "var/lib/agent-platform/measure/disk.jsonl").write_text("{bad\n", encoding="utf-8")
        res_s2 = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
        self.assertEqual(res_s2.returncode, 0, res_s2.stderr)
        rec_s2 = json.loads(self.out.read_text(encoding="utf-8"))
        self.assertFalse(src_map(rec_s2)["server"]["ok"])
        self.assertEqual(rec_s2["hosts"]["server"]["disk_line_gb"], 15)
        self.assertEqual(rec_s2["hosts"]["server"]["disk_series"], [])
        self.assertIsNotNone(rec_s2["hosts"]["server"]["memory_free_mb"])

        # 6. pc fails -> ok false, null memory.
        self._install_default_host()
        (self.fs_root / "var/lib/agent-platform/pc-memory/windows.json").write_text("{bad", encoding="utf-8")
        res_pc = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
        self.assertEqual(res_pc.returncode, 0, res_pc.stderr)
        rec_pc = json.loads(self.out.read_text(encoding="utf-8"))
        self.assertFalse(src_map(rec_pc)["pc"]["ok"])
        self.assertIsNone(rec_pc["hosts"]["pc"]["memory_free_mb"])

        # 7. cloud fails -> ok false, null fields.
        self._install_default_host()
        (self.fs_root / "var/lib/agent-platform/cloud-usage.json").write_text("{bad", encoding="utf-8")
        res_cl = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
        self.assertEqual(res_cl.returncode, 0, res_cl.stderr)
        rec_cl = json.loads(self.out.read_text(encoding="utf-8"))
        self.assertFalse(src_map(rec_cl)["cloud"]["ok"])
        self.assertIsNone(rec_cl["hosts"]["cloud"]["on"])
        self.assertIsNone(rec_cl["hosts"]["cloud"]["hours_month"])

        # 8. gate: one half failing keeps the other half and sets ok false.
        self._install_default_host()
        self.set_systemctl_fixture({"fail": True})
        res_g1 = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
        self.assertEqual(res_g1.returncode, 0, res_g1.stderr)
        rec_g1 = json.loads(self.out.read_text(encoding="utf-8"))
        self.assertFalse(src_map(rec_g1)["gate"]["ok"])
        self.assertEqual(rec_g1["gate"]["state"], "open")
        self.assertEqual(rec_g1["gate"]["service"], "unknown")

        self._install_fakes()
        (self.fs_root / "var/lib/agent-platform/cloud-cost/watch.log").unlink()
        res_g2 = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
        self.assertEqual(res_g2.returncode, 0, res_g2.stderr)
        rec_g2 = json.loads(self.out.read_text(encoding="utf-8"))
        self.assertFalse(src_map(rec_g2)["gate"]["ok"])
        self.assertEqual(rec_g2["gate"]["state"], "unknown")
        self.assertTrue(rec_g2["gate"]["stale"])
        self.assertEqual(rec_g2["gate"]["service"], "ok")

        # 9. alerts fails -> ok false, server/github null.
        self._install_default_host()
        self._install_fakes()
        self.set_ont_fixture({"search_fail": ["finding"]})
        res_a = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
        self.assertEqual(res_a.returncode, 0, res_a.stderr)
        rec_a = json.loads(self.out.read_text(encoding="utf-8"))
        self.assertFalse(src_map(rec_a)["alerts"]["ok"])
        self.assertIsNone(rec_a["alerts"]["server"])
        self.assertIsNone(rec_a["alerts"]["github"])
        self.assertIsNone(rec_a["alerts"]["pc"])
        self.assertIsNone(rec_a["alerts"]["cloud"])

    # spec: specs/ap/observatory.md#R23
    def test_totals_counts_all_fields_in_window(self) -> None:
        inputs = make_inputs(
            intents=[make_intent("w1")],
            log=[
                make_log_row("rr1", "2026-12-25T05:00:00Z", "record_request", keys={"request": "q1"}, p={"said_at": "2026-12-25T05:00:00Z"}),
                make_log_row("rt1", "2026-12-25T05:01:00Z", "route_request", p={"request": "q1", "subject": "w1"}),
                make_log_row("rr2", "2026-12-25T05:02:00Z", "record_request", keys={"request": "q2"}, p={"said_at": "2026-12-25T05:02:00Z"}),
                make_log_row("ru1", "2026-12-25T05:03:00Z", "start_run", keys={"run": "r1"}, p={"intent": "w1", "role": "implementer", "model": "opus"}),
                make_log_row("ru-l", "2026-12-25T05:04:00Z", "start_run", keys={"run": "r2"}, p={"intent": "w1", "role": "lead", "model": "opus"}),
                make_log_row("rv1", "2026-12-25T05:05:00Z", "start_unit_review", keys={"review": "v1"}, p={"intent": "w1", "model": "neon", "repository": "o/r", "pull_request": 1}),
                make_log_row("cm1", "2026-12-25T05:06:00Z", "close_merge", p={"merge": "m1", "outcome": "landed"}),
                make_log_row("mi1", "2026-12-25T05:07:00Z", "mark_merge_installed", p={"merge": "m1"}),
                make_log_row("ci1", "2026-12-25T05:08:00Z", "close_install", p={"install": "i1", "outcome": "installed"}),
                make_log_row("ci2", "2026-12-25T05:09:00Z", "close_install", p={"install": "i2", "outcome": "failed"}),
                make_log_row("ref1", "2026-12-25T05:10:00Z", "draft_intent", outcome="refused"),
                make_log_row("dec1", "2026-12-25T05:11:00Z", "record_decision", p={"intent": "w1"}),
                make_log_row("cl1", "2026-12-25T05:12:00Z", "close_intent", p={"intent": "w1"}),
            ],
        )
        _, rec = self.project(inputs)
        self.assertEqual(
            rec["totals"],
            {
                "words": 2,
                "words_without_work": 1,
                "runs": 1,
                "reviews": 1,
                "merges": 1,
                "installs": 1,
                "refused": 1,
                "decisions": 1,
                "closed": 1,
            },
        )

    # spec: specs/ap/observatory.md#R24
    def test_caps_and_invalid_identifiers(self) -> None:
        inputs = make_inputs(
            intents=[make_intent("Bad Key With Space"), make_intent("w-ok")],
            panes=[
                make_pane(f"s-{i}", f"lead-r{i:02d}-1") for i in range(26)
            ]
            + [make_pane("s-bad", "lead-BAD_NAME")],
            questions=[
                make_question(f"q-{i:02d}", asked_at=at_offset("2026-12-25T02:00:00Z", minutes=i))
                for i in range(34)
            ],
            findings=[
                make_finding(f"watch-services-{i}", severity="act", unit=f"svc-{i:02d}.service")
                for i in range(34)
            ],
            log=[
                make_log_row("am-bad", "2026-12-25T04:00:00Z", "amend_intent", p={"intent": "Bad Key With Space"}),
                make_log_row("rv-bad", "2026-12-25T05:00:00Z", "start_unit_review", keys={"review": "r1"}, p={"intent": "w-ok", "model": "opus", "repository": "owner/bad repo!", "pull_request": 1}),
            ],
        )
        _, rec = self.project(inputs)
        self.assertEqual(len(rec["leads"]), 24)
        self.assertEqual(len(rec["waits"]), 32)
        self.assertEqual(len(rec["alerts"]["server"]), 32)
        self.assertEqual([w["key"] for w in rec["works"]], ["w-ok"])
        review_ev = [e for e in rec["events"] if e["what"] == "review"]
        self.assertEqual(len(review_ev), 1)
        self.assertIsNone(review_ev[0]["repo"])
        chk = self.check_record(rec)
        self.assertEqual((chk.returncode, chk.stdout, chk.stderr), (0, "", ""))

        # Invalid unit name becomes null rather than being altered or dropping the alert.
        _, rec_u = self.project(
            make_inputs(findings=[make_finding("watch-services-bad", severity="act", unit="bad unit/name")])
        )
        self.assertEqual(len(rec_u["alerts"]["server"]), 1)
        self.assertIsNone(rec_u["alerts"]["server"][0]["unit"])
        self.assertEqual(self.check_record(rec_u).returncode, 0)

    # spec: specs/ap/observatory.md#R5
    # spec: specs/ap/observatory.md#R17
    def test_cloud_unreadable_open_start_gives_null_on_and_since_keeps_hours(self) -> None:
        self._write_host_file(
            "var/lib/agent-platform/cloud-usage.json",
            json.dumps({"open_start": "not-a-time", "month_seconds": 3959}) + "\n",
        )
        res, inp = self.collect()
        self.assertEqual(res.returncode, 0, res.stderr)
        assert inp is not None
        self.assertFalse({s["id"]: s for s in inp["sources"]}["cloud"]["ok"])
        self.assertIsNone(inp["host"]["cloud"]["open_start"])
        _, rec = self.project(inp)
        self.assertEqual(
            rec["hosts"]["cloud"],
            {"on": None, "since": None, "hours_month": 1.0, "hours_line": 100},
        )
        # Direct project call with unreadable open_start even if source ok=True.
        _, rec2 = self.project(make_inputs(host=make_host(cloud={"open_start": "not-a-time", "month_seconds": 3959, "hours_line": 100})))
        self.assertEqual(
            rec2["hosts"]["cloud"],
            {"on": None, "since": None, "hours_month": 1.0, "hours_line": 100},
        )

    # spec: specs/ap/observatory.md#R21
    def test_files_unreadable_dir_missing_dir_and_disk_series(self) -> None:
        from unittest import mock

        mod = self._mod()
        ws = self.fs_root / "root/workspace/work/ws-1"
        sub = ws / "sub"
        idir = ws / "interview"
        sub.mkdir(parents=True)
        idir.mkdir(parents=True)
        old_env = dict(os.environ)
        os.environ.update(self.env)
        try:
            # Missing directory is no fault.
            ok_miss, _, _ = mod.collect_files_and_rounds([make_intent("w-miss", directory="ws-missing")], parse_iso(WINDOW_FLOOR), parse_iso(READ_AT))
            self.assertTrue(ok_miss)

            # Unreadable subdir (works even as root): triggers os.walk onerror -> files ok=False.
            orig_scandir = os.scandir

            def fail_sub(path):
                if str(path) == str(sub):
                    raise PermissionError(errno.EACCES, "denied", str(path))
                return orig_scandir(path)

            with mock.patch.object(os, "scandir", side_effect=fail_sub):
                ok_sub, _, _ = mod.collect_files_and_rounds([make_intent("w1", directory="ws-1")], parse_iso(WINDOW_FLOOR), parse_iso(READ_AT))
            self.assertFalse(ok_sub)

            # Unreadable interview dir -> files ok=False.
            def fail_idir(path):
                if str(path) == str(idir):
                    raise PermissionError(errno.EACCES, "denied", str(path))
                return orig_scandir(path)

            with mock.patch.object(os, "scandir", side_effect=fail_idir):
                ok_id, _, _ = mod.collect_files_and_rounds([make_intent("w1", directory="ws-1")], parse_iso(WINDOW_FLOOR), parse_iso(READ_AT))
            self.assertFalse(ok_id)
        finally:
            os.environ.clear()
            os.environ.update(old_env)

        # Empty disk series makes server ok=False.
        self._install_default_host()
        (self.fs_root / "var/lib/agent-platform/measure/disk.jsonl").write_text("\n", encoding="utf-8")
        res_empty, inp_empty = self.collect()
        self.assertEqual(res_empty.returncode, 0, res_empty.stderr)
        assert inp_empty is not None
        self.assertFalse({s["id"]: s for s in inp_empty["sources"]}["server"]["ok"])

        # Valid disk series line from before the window stays server ok=True with empty series.
        (self.fs_root / "var/lib/agent-platform/measure/disk.jsonl").write_text(
            json.dumps({"at": at_offset(WINDOW_FLOOR, hours=-1), "fs": {"free_bytes": 1000}}) + "\n",
            encoding="utf-8",
        )
        res_pre, inp_pre = self.collect()
        self.assertEqual(res_pre.returncode, 0, res_pre.stderr)
        assert inp_pre is not None
        self.assertTrue({s["id"]: s for s in inp_pre["sources"]}["server"]["ok"])
        self.assertEqual(inp_pre["host"]["server"]["disk_series"], [])

    # spec: specs/ap/observatory.md#R21
    def test_files_unreadable_file_and_vanished_file(self) -> None:
        from unittest import mock

        mod = self._mod()
        ws = self.fs_root / "root/workspace/work/ws-stat"
        idir = ws / "interview"
        idir.mkdir(parents=True)
        note = ws / "DESIGN-a.md"
        note.write_text("x", encoding="utf-8")
        self._set_mtime(note, "2026-12-25T12:00:00Z")
        rjson = idir / "r1.json"
        rjson.write_text("{}", encoding="utf-8")
        rlink = idir / "r1.link.md"
        rlink.write_text("link", encoding="utf-8")
        self._set_mtime(rlink, "2026-12-25T12:00:00Z")

        intents = [make_intent("w1", directory="ws-stat")]
        win_from, win_to = parse_iso(WINDOW_FLOOR), parse_iso(READ_AT)
        orig_lstat = os.lstat
        orig_scandir = os.scandir

        class _FakeEntry:
            def __init__(self, inner, *, is_file_exc: OSError | None = None, stat_exc: OSError | None = None) -> None:
                self._inner = inner
                self.name = inner.name
                self._is_file_exc = is_file_exc
                self._stat_exc = stat_exc

            def is_dir(self, *, follow_symlinks: bool = True) -> bool:
                return self._inner.is_dir(follow_symlinks=follow_symlinks)

            def is_file(self, *, follow_symlinks: bool = True) -> bool:
                if self._is_file_exc is not None:
                    raise self._is_file_exc
                return self._inner.is_file(follow_symlinks=follow_symlinks)

            def stat(self, *, follow_symlinks: bool = True):
                if self._stat_exc is not None:
                    raise self._stat_exc
                return self._inner.stat(follow_symlinks=follow_symlinks)

        class _FakeScanCtx:
            def __init__(self, ctx, is_file_exc: OSError | None = None, stat_exc: OSError | None = None) -> None:
                self._ctx = ctx
                self._is_file_exc = is_file_exc
                self._stat_exc = stat_exc
                self._it = None

            def __enter__(self):
                self._it = self._ctx.__enter__()
                return self

            def __exit__(self, *args):
                return self._ctx.__exit__(*args)

            def __iter__(self):
                return self

            def __next__(self):
                if self._it is None:
                    self._it = iter(self._ctx)
                e = next(self._it)
                if e.name == "r1.link.md":
                    return _FakeEntry(e, is_file_exc=self._is_file_exc, stat_exc=self._stat_exc)
                return e

        old_env = dict(os.environ)
        os.environ.update(self.env)
        try:
            def lstat_denied(path):
                if str(path) == str(note):
                    raise PermissionError(errno.EACCES, "denied", str(path))
                return orig_lstat(path)

            with mock.patch.object(os, "lstat", side_effect=lstat_denied):
                ok, _, _ = mod.collect_files_and_rounds(intents, win_from, win_to)
            self.assertFalse(ok)

            def lstat_gone(path):
                if str(path) == str(note):
                    raise FileNotFoundError(errno.ENOENT, "gone", str(path))
                return orig_lstat(path)

            with mock.patch.object(os, "lstat", side_effect=lstat_gone):
                ok, _, _ = mod.collect_files_and_rounds(intents, win_from, win_to)
            self.assertTrue(ok)

            def scan_stat_denied(path):
                ctx = orig_scandir(path)
                if str(path) == str(idir):
                    return _FakeScanCtx(ctx, stat_exc=PermissionError(errno.EACCES, "denied", str(rlink)))
                return ctx

            with mock.patch.object(os, "scandir", side_effect=scan_stat_denied):
                ok, _, _ = mod.collect_files_and_rounds(intents, win_from, win_to)
            self.assertFalse(ok)

            def scan_stat_gone(path):
                ctx = orig_scandir(path)
                if str(path) == str(idir):
                    return _FakeScanCtx(ctx, stat_exc=FileNotFoundError(errno.ENOENT, "gone", str(rlink)))
                return ctx

            with mock.patch.object(os, "scandir", side_effect=scan_stat_gone):
                ok, _, _ = mod.collect_files_and_rounds(intents, win_from, win_to)
            self.assertTrue(ok)

            def scan_isfile_denied(path):
                ctx = orig_scandir(path)
                if str(path) == str(idir):
                    return _FakeScanCtx(ctx, is_file_exc=PermissionError(errno.EACCES, "denied", str(rlink)))
                return ctx

            with mock.patch.object(os, "scandir", side_effect=scan_isfile_denied):
                ok, _, _ = mod.collect_files_and_rounds(intents, win_from, win_to)
            self.assertFalse(ok)

            def scan_isfile_gone(path):
                ctx = orig_scandir(path)
                if str(path) == str(idir):
                    return _FakeScanCtx(ctx, is_file_exc=FileNotFoundError(errno.ENOENT, "gone", str(rlink)))
                return ctx

            with mock.patch.object(os, "scandir", side_effect=scan_isfile_gone):
                ok, _, _ = mod.collect_files_and_rounds(intents, win_from, win_to)
            self.assertTrue(ok)
        finally:
            os.environ.clear()
            os.environ.update(old_env)

    # spec: specs/ap/observatory.md#R20
    def test_hex40_keys_left_out_by_project_and_record_valid(self) -> None:
        inputs = make_inputs(
            intents=[
                make_intent(SENTINEL_HEX40),
                make_intent(f"work-{SENTINEL_HEX40}"),
                make_intent("w-ok"),
            ],
            questions=[
                make_question(SENTINEL_HEX40, intent="w-ok"),
                make_question(f"q-{SENTINEL_HEX40}", intent="w-ok"),
                make_question("q-ok", intent="w-ok"),
            ],
            panes=[make_pane("s-hex", f"lead-{SENTINEL_HEX40}")],
            findings=[make_finding("watch-services-1", severity="act", unit=f"{SENTINEL_HEX40}.service")],
            log=[
                make_log_row("am-ok", "2026-12-25T05:00:00Z", "amend_intent", p={"intent": "w-ok"}),
                make_log_row("rv-hex", "2026-12-25T05:01:00Z", "start_unit_review", keys={"review": "rv1"}, p={"intent": "w-ok", "model": "opus", "repository": f"owner/{SENTINEL_HEX40}", "pull_request": 1}),
            ],
            rounds=[{"directory": SENTINEL_HEX40, "round": 1, "given_at": "2026-12-25T05:00:00Z"}],
        )
        inputs["intents"].append(make_intent("w-dir-1", directory=SENTINEL_HEX40))
        inputs["intents"].append(make_intent("w-dir-2", directory=SENTINEL_HEX40))
        res, rec = self.project(inputs)
        self.assertNotIn(SENTINEL_HEX40, res.stdout)
        self.assertEqual([w["key"] for w in rec["works"]], ["w-ok"])
        self.assertEqual([w["id"] for w in rec["waits"]], ["q-ok"])
        self.assertEqual(rec["leads"], [])
        self.assertIsNone(rec["alerts"]["server"][0]["unit"])
        self.assertIsNone([e for e in rec["events"] if e["what"] == "review"][0]["repo"])
        chk = self.check_record(rec)
        self.assertEqual((chk.returncode, chk.stdout, chk.stderr), (0, "", ""))

    # spec: specs/ap/observatory.md#R5
    # spec: specs/ap/observatory.md#R21
    def test_pc_unreadable_at_sets_source_not_ok(self) -> None:
        self._write_host_file(
            "var/lib/agent-platform/pc-memory/windows.json",
            json.dumps({"at": "not-a-time", "free_mb": 4096}) + "\n",
        )
        res, inp = self.collect()
        self.assertEqual(res.returncode, 0, res.stderr)
        assert inp is not None
        self.assertFalse({s["id"]: s for s in inp["sources"]}["pc"]["ok"])

    # spec: specs/ap/observatory.md#R9
    # spec: specs/ap/observatory.md#R13
    # spec: specs/ap/observatory.md#R23
    def test_request_all_sequences_model_r9(self) -> None:
        # Small model of ontology/work.schema.json for the five request actions:
        # record_request, route_request, set_request_aside, supersede_request, draft_intent(origin).
        mod = self._mod()
        intents = ("w1", "w2")
        base_intents = [make_intent(k) for k in intents]

        def ts_of(step: int) -> str:
            return at_offset("2026-12-25T05:00:00Z", minutes=step)

        def step_model(state: tuple, act: tuple) -> tuple:
            reqs, drafted, nr = state
            op = act[0]
            nreqs = dict(reqs)
            if op == "record":
                rk = f"r{nr}"
                nreqs[rk] = {
                    "status": "current",
                    "route": "unrouted",
                    "has_subject": False,
                    "subject": None,
                    "origin": None,
                    "supersedes": None,
                    "said_at": ts_of(nr),
                }
                return (nreqs, drafted, nr + 1)
            if op == "route":
                _, rk, subj = act
                r = dict(reqs[rk])
                assert r["status"] == "current"
                r.update(route="subject", has_subject=True, subject=subj, origin=None)
                nreqs[rk] = r
                return (nreqs, drafted, nr)
            if op == "aside":
                _, rk = act
                r = dict(reqs[rk])
                assert r["status"] == "current"
                r.update(route="aside", has_subject=False, subject=None, origin=None)
                nreqs[rk] = r
                return (nreqs, drafted, nr)
            if op == "supersede":
                _, rk = act
                old = dict(reqs[rk])
                assert old["status"] == "current"
                old["status"] = "superseded"
                nrk = f"r{nr}"
                nreqs[rk] = old
                nreqs[nrk] = {
                    "status": "current",
                    "route": "unrouted",
                    "has_subject": False,
                    "subject": None,
                    "origin": None,
                    "supersedes": rk,
                    "said_at": ts_of(nr),
                }
                return (nreqs, drafted, nr + 1)
            assert op == "draft"
            _, ik, rk = act
            r = dict(reqs[rk])
            assert r["status"] == "current" and ik not in drafted
            r.update(route="intent", origin=ik)
            nreqs[rk] = r
            return (nreqs, drafted | {ik}, nr)

        def admitted(state: tuple) -> list[tuple]:
            reqs, drafted, _ = state
            acts: list[tuple] = [("record",)]
            for rk in sorted(reqs):
                if reqs[rk]["status"] != "current":
                    continue
                acts.extend([("route", rk, "w1"), ("route", rk, "w2"), ("route", rk, None), ("aside", rk), ("supersede", rk)])
                for ik in intents:
                    if ik not in drafted:
                        acts.append(("draft", ik, rk))
            return acts

        seqs: list[tuple[tuple, tuple]] = []

        def explore(state: tuple, seq: tuple) -> None:
            if seq:
                seqs.append((seq, state))
            if len(seq) == 4:
                return
            for act in admitted(state):
                explore(step_model(state, act), seq + (act,))

        explore(({}, frozenset(), 0), ())

        def seq_to_log(seq: tuple) -> list[dict]:
            log: list[dict] = []
            nr = 0
            for idx, act in enumerate(seq):
                at = ts_of(idx)
                rid = f"a{idx}"
                op = act[0]
                if op == "record":
                    rk = f"r{nr}"
                    nr += 1
                    log.append(make_log_row(rid, at, "record_request", keys={"request": rk}, p={"said_at": ts_of(nr - 1)}))
                elif op == "route":
                    _, rk, subj = act
                    p: dict[str, object] = {"request": rk}
                    if subj is not None:
                        p["subject"] = subj
                    log.append(make_log_row(rid, at, "route_request", keys={"request": rk}, p=p))
                elif op == "aside":
                    _, rk = act
                    log.append(make_log_row(rid, at, "set_request_aside", keys={"request": rk}, p={"request": rk}))
                elif op == "supersede":
                    _, rk = act
                    nrk = f"r{nr}"
                    nr += 1
                    log.append(make_log_row(rid, at, "supersede_request", keys={"request": nrk}, p={"request": rk}))
                else:
                    _, ik, rk = act
                    log.append(make_log_row(rid, at, "draft_intent", keys={"intent": ik}, p={"intent": ik, "origin": rk}))
            return log

        def expected(state: tuple) -> tuple[list[tuple[str, str | None]], dict[str, dict], int, int]:
            reqs, _, _ = state
            words: list[tuple[str, str | None]] = []
            for rk in sorted(reqs):
                r = reqs[rk]
                if r["status"] == "superseded" or r["route"] == "aside":
                    continue
                cur = rk
                ik: str | None = None
                has_ik = False
                while True:
                    cr = reqs[cur]
                    if not has_ik:
                        if cr["has_subject"]:
                            ik, has_ik = cr["subject"], True
                        elif cr["origin"] is not None:
                            ik, has_ik = cr["origin"], True
                    if cr["supersedes"] is None:
                        break
                    cur = cr["supersedes"]
                words.append((reqs[cur]["said_at"], ik))
            words.sort(key=lambda x: x[0])
            req_st: dict[str, dict] = {}
            for wk in intents:
                ats = [at for at, ik in words if ik == wk]
                req_st[wk] = (
                    {"grade": "recorded", "n": len(ats), "last_at": max(ats), "running": 0}
                    if ats
                    else {"grade": "none", "n": 0, "last_at": None, "running": 0}
                )
            return words, req_st, len(words), sum(1 for _, ik in words if ik is None)

        empty_st = {"grade": "none", "n": 0, "last_at": None, "running": 0}
        mismatches: list[tuple] = []
        for seq, st in seqs:
            exp_words, exp_req_st, exp_tw, exp_tw0 = expected(st)
            rec = mod.project_inputs(make_inputs(intents=base_intents, log=seq_to_log(seq)))
            wkeys = [w["key"] for w in rec["works"]]
            got_words = [(e["at"], wkeys[e["work"]] if e["work"] is not None else None) for e in rec["events"] if e["what"] == "words"]
            works_by_key = {w["key"]: dict(zip(STATIONS, w["stations"]))["request"] for w in rec["works"]}
            got_req_st = {wk: works_by_key.get(wk, empty_st) for wk in intents}
            got_tw = rec["totals"]["words"]
            got_tw0 = rec["totals"]["words_without_work"]
            if (got_words, got_req_st, got_tw, got_tw0) != (exp_words, exp_req_st, exp_tw, exp_tw0):
                mismatches.append((seq, (exp_words, exp_tw, exp_tw0), (got_words, got_tw, got_tw0)))
        self.assertEqual(
            len(mismatches),
            0,
            f"{len(mismatches)}/{len(seqs)} request sequences mismatched; first={mismatches[0] if mismatches else None}",
        )

    # spec: specs/ap/observatory.md#R6
    def test_cut_at_every_save_first_and_second_run(self) -> None:
        from unittest import mock

        mod = self._mod()
        t1 = "2026-12-26T03:00:00Z"
        t2 = "2026-12-26T04:00:00Z"
        c1 = "1111111111111111111111111111111111111111"
        c2 = "2222222222222222222222222222222222222222"
        rows1 = [
            make_ont_log_row("rr-1", "2026-12-25T10:00:00Z", "record_request", edits=[{"change": "initial", "id": make_obj_ref("request", "req-1")}], parameters={"said_at": "2026-12-25T10:00:00Z"}),
            make_ont_log_row("rt-1", "2026-12-25T10:01:00Z", "route_request", parameters={"request": make_obj_ref("request", "req-1"), "subject": make_obj_ref("intent", "w1")}),
            make_ont_log_row("u-1", "2026-12-25T10:02:00Z", "record_use", parameters={"unit": make_obj_ref("unit", "u1")}),
            make_ont_log_row("cm-1", "2026-12-25T10:03:00Z", "close_merge", parameters={"merge": make_obj_ref("merge", "m1"), "outcome": "landed", "merged_commit": c1}),
        ]
        rows2 = rows1 + [
            make_ont_log_row("rr-2", "2026-12-26T03:10:00Z", "record_request", edits=[{"change": "initial", "id": make_obj_ref("request", "req-2")}], parameters={"said_at": "2026-12-26T03:10:00Z"}),
            make_ont_log_row("rt-2", "2026-12-26T03:11:00Z", "route_request", parameters={"request": make_obj_ref("request", "req-2"), "subject": make_obj_ref("intent", "w1")}),
            make_ont_log_row("u-2", "2026-12-26T03:12:00Z", "record_use", parameters={"unit": make_obj_ref("unit", "u2")}),
            make_ont_log_row("cm-2", "2026-12-26T03:13:00Z", "close_merge", parameters={"merge": make_obj_ref("merge", "m2"), "outcome": "landed", "merged_commit": c2}),
        ]
        self.set_git_fixture(
            {
                "commits": {
                    c1: {"files": ["specs/ap/first.md"]},
                    c2: {"files": ["specs/ap/second.md"]},
                }
            }
        )
        self.set_herdr_fixture({"payload": {"result": {"agents": [make_herdr_agent("s1", "lead-alpha")]}}})

        def configure(rows: list[dict], gets: dict[str, dict]) -> None:
            self.set_ont_fixture(
                {
                    "log_applied_rows": rows,
                    "search": {"intent": [make_search_obj("intent", "w1", {"status": "confirmed", "lead_session": "s1"})]},
                    "get": gets,
                }
            )

        gets1 = {
            "unit:u1": make_get_obj("unit", "u1", {"intent": make_obj_ref("intent", "w1")}),
            "merge:m1": make_get_obj("merge", "m1", {"intent": make_obj_ref("intent", "w1"), "repository": "owner/lifecycle-platform"}),
        }
        gets2 = {
            **gets1,
            "unit:u2": make_get_obj("unit", "u2", {"intent": make_obj_ref("intent", "w1")}),
            "merge:m2": make_get_obj("merge", "m2", {"intent": make_obj_ref("intent", "w1"), "repository": "owner/lifecycle-platform"}),
        }

        orig_save = mod.save_state

        def run_collect(state_dir: Path, now_iso: str, fail_at: int | None = None) -> tuple[list[str], bytes]:
            seen: list[str] = []

            def wrapped_save(sd: str, name: str, data: object) -> None:
                seen.append(name)
                if fail_at is not None and len(seen) == fail_at:
                    raise OSError(errno.EIO, f"simulated cut at save {fail_at} ({name})")
                orig_save(sd, name, data)

            old_env = dict(os.environ)
            os.environ.update(self.env)
            try:
                with mock.patch.object(mod, "save_state", side_effect=wrapped_save):
                    inp, fatal = mod.do_collect(str(state_dir), parse_iso(now_iso))
                self.assertFalse(fatal)
                return seen, mod.serialize_record(mod.project_inputs(inp))
            finally:
                os.environ.clear()
                os.environ.update(old_env)

        # First run: uncut reference and cut at every k in 1..N1.
        configure(rows1, gets1)
        base_state = self.root / "cut-base"
        saves1, ref1 = run_collect(base_state, t1)
        rec1 = json.loads(ref1.decode("utf-8"))
        st1 = dict(zip(STATIONS, rec1["works"][0]["stations"]))
        self.assertEqual((st1["spec"]["n"], st1["use"]["n"]), (1, 1))
        fails1: list[tuple[int, str]] = []
        for k in range(1, len(saves1) + 1):
            sd = self.root / f"cut-r1-{k}"
            with self.assertRaises(OSError):
                run_collect(sd, t1, fail_at=k)
            _, got = run_collect(sd, t1)
            if got != ref1:
                fails1.append((k, saves1[k - 1]))

        # Second run: new rows, landed merge touching specs/, and object read by ont get.
        configure(rows2, gets2)
        ref2_state = self.root / "cut-ref2"
        shutil.copytree(base_state, ref2_state)
        saves2, ref2 = run_collect(ref2_state, t2)
        rec2 = json.loads(ref2.decode("utf-8"))
        st2 = dict(zip(STATIONS, rec2["works"][0]["stations"]))
        self.assertEqual((st2["spec"]["n"], st2["use"]["n"], rec2["totals"]["words"]), (2, 2, 2))
        fails2: list[tuple[int, str]] = []
        for k in range(1, len(saves2) + 1):
            sd = self.root / f"cut-r2-{k}"
            shutil.copytree(base_state, sd)
            with self.assertRaises(OSError):
                run_collect(sd, t2, fail_at=k)
            _, got = run_collect(sd, t2)
            if got != ref2:
                fails2.append((k, saves2[k - 1]))
        self.assertEqual(
            (fails1, fails2),
            ([], []),
            f"cuts lost data: run1 N={len(saves1)} saves={saves1} fails={fails1}; run2 N={len(saves2)} saves={saves2} fails={fails2}",
        )

    # spec: specs/ap/observatory.md#R9
    def test_git_diff_uses_z_for_non_ascii_spec_path(self) -> None:
        c_u = "3333333333333333333333333333333333333333"
        self.set_git_fixture({"commits": {c_u: {"files": ["specs/caf\u00e9.md"]}}})
        self.set_ont_fixture(
            {
                "log_applied_rows": [
                    make_ont_log_row(
                        "cm-u",
                        "2026-12-25T10:00:00Z",
                        "close_merge",
                        parameters={"merge": make_obj_ref("merge", "m-u"), "outcome": "landed", "merged_commit": c_u},
                    )
                ],
                "get": {"merge:m-u": make_get_obj("merge", "m-u", {"repository": "owner/lifecycle-platform"})},
            }
        )
        res, inp = self.collect()
        self.assertEqual(res.returncode, 0, res.stderr)
        assert inp is not None
        git_calls = self.read_calls("git")
        self.assertTrue(git_calls)
        self.assertIn("-z", git_calls[0]["argv"])
        self.assertEqual(inp["specs"], ["m-u"])

    # spec: specs/ap/observatory.md#R6
    def test_ont_log_withheld_or_skipped_sets_store_log_not_ok(self) -> None:
        row_a = make_ont_log_row("am-1", "2026-12-25T10:00:00Z", "amend_intent", parameters={"intent": make_obj_ref("intent", "w1")})
        row_r = make_ont_log_row("rf-1", "2026-12-25T10:01:00Z", "amend_intent", outcome="refused", request_id="rq-1")
        cases = (
            ("applied-withheld", [{"rows": [row_a], "continuation": None, "withheld": 1}], [{"rows": [row_r], "continuation": None}], False),
            ("refused-skipped", [{"rows": [row_a], "continuation": None}], [{"rows": [row_r], "continuation": None, "skipped": 2}], False),
            ("applied-empty-withheld", [{"rows": [row_a], "continuation": "c:1"}, {"rows": [], "continuation": None, "withheld": 1}], [{"rows": [row_r], "continuation": None}], False),
            ("refused-empty-skipped", [{"rows": [row_a], "continuation": None}], [{"rows": [row_r], "continuation": "c:1"}, {"rows": [], "continuation": "c:2"}, {"rows": [], "continuation": None, "skipped": 1}], False),
            ("clean", [{"rows": [row_a], "continuation": None}], [{"rows": [row_r], "continuation": None}], True),
        )
        for label, app_pages, ref_pages, exp_ok in cases:
            with self.subTest(label=label):
                sd = self.root / f"log-ws-{label}"
                self.set_ont_fixture({"log_applied_pages": app_pages, "log_refused_pages": ref_pages})
                res = self.run_cli(["collect", "--state", str(sd), "--now", READ_AT])
                self.assertEqual(res.returncode, 0, res.stderr)
                inp = json.loads(res.stdout)
                sl = {s["id"]: s for s in inp["sources"]}["store_log"]
                self.assertEqual(sl["ok"], exp_ok)
                self.assertEqual(sl["read_at"], READ_AT if exp_ok else None)
                self.assertEqual(sorted(r["id"] for r in inp["log"]), sorted(["am-1", hashlib.sha256(b"rq-1").hexdigest()[:32]]))


class TestExplanationsAndRoad(ObservatoryTestBase):
    def _write_explain_file(self, rel: str, content: bytes, mtime: str = "2026-12-25T12:00:00Z") -> tuple[Path, str]:
        p = self.fs_root / rel.lstrip("/")
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(content)
        self._set_mtime(p, mtime)
        return p, hashlib.sha256(content).hexdigest()

    def _write_sources_json(self, path: Path, items: list[dict], *, units: list[str] | None = None, workflows: list[str] | None = None, checked_at: str = READ_AT) -> Path:
        payload = {
            "v": "observatory-sources/v1",
            "checked_at": checked_at,
            "items": items,
            "known": {
                "units": units if units is not None else [],
                "workflows": workflows if workflows is not None else [],
            },
        }
        path.write_text(json.dumps(payload), encoding="utf-8")
        return path

    # spec: specs/ap/observatory.md#R1
    # spec: specs/ap/observatory.md#R25
    # spec: specs/ap/observatory.md#R27
    # spec: specs/ap/observatory.md#R28
    def test_explanations_states_and_order_when_files_differ(self) -> None:
        _, sha_same = self._write_explain_file(
            "root/.agents/doc-same.md", b"alpha line\nbeta line\n", "2026-12-25T08:00:00Z"
        )
        _, _sha_kept = self._write_explain_file(
            "root/workspace/platforms/lifecycle-platform/doc-kept.md", b"keep me\nextra edit\n", "2026-12-25T09:00:00Z"
        )
        _, sha_kept_newer = self._write_explain_file(
            "root/.agents/doc-kept-newer.md", b"keep me too\nupdated\n", "2026-12-25T15:00:00Z"
        )
        _, _sha_changed = self._write_explain_file(
            "root/.agents/doc-changed.md", b"new words only\n", "2026-12-25T10:00:00Z"
        )
        _, sha_changed_newer = self._write_explain_file(
            "root/.agents/doc-changed-newer.md", b"other text\n", "2026-12-25T16:00:00Z"
        )
        big = self.fs_root / "root/.agents/too-big.md"
        big.parent.mkdir(parents=True, exist_ok=True)
        big.write_bytes(b"a" * 2_000_001)
        sha_big = hashlib.sha256(b"a" * 10).hexdigest()
        (self.fs_root / "root/.agents/a-dir").mkdir(parents=True, exist_ok=True)
        _, sha_out = self._write_explain_file("etc/outside.md", b"outside\n", "2026-12-25T11:00:00Z")
        wrong_sha = "f" * 64
        items = [
            {"id": "z-same", "files": [{"path": "/root/.agents/doc-same.md", "sha256": sha_same.upper(), "passages": ["alpha line"]}]},
            {"id": "a-same-empty-passages", "files": [{"path": "/root/.agents/doc-same.md", "sha256": sha_same, "passages": []}]},
            {"id": "b-kept", "files": [{"path": "/root/workspace/platforms/lifecycle-platform/doc-kept.md", "sha256": wrong_sha, "passages": ["keep me"]}]},
            {"id": "c-changed", "files": [{"path": "/root/.agents/doc-changed.md", "sha256": wrong_sha, "passages": ["old words"]}]},
            {"id": "d-miss-absent", "files": [{"path": "/root/.agents/no-such-file.md", "sha256": wrong_sha, "passages": []}]},
            {"id": "e-miss-big", "files": [{"path": "/root/.agents/too-big.md", "sha256": sha_big, "passages": []}]},
            {"id": "f-miss-dir", "files": [{"path": "/root/.agents/a-dir", "sha256": wrong_sha, "passages": []}]},
            {"id": "g-miss-outside", "files": [{"path": "/etc/outside.md", "sha256": sha_out, "passages": ["outside"]}]},
            {"id": "h-miss-rel", "files": [{"path": "root/.agents/doc-same.md", "sha256": sha_same, "passages": []}]},
            {"id": "i-empty-files", "files": []},
            # Precedence when files of one item differ: missing > changed > kept > same.
            {
                "id": "m-same-kept",
                "files": [
                    {"path": "/root/.agents/doc-same.md", "sha256": sha_same, "passages": ["alpha line"]},
                    {"path": "/root/workspace/platforms/lifecycle-platform/doc-kept.md", "sha256": wrong_sha, "passages": ["keep me"]},
                ],
            },
            {
                "id": "n-kept-changed-newer-kept",
                "files": [
                    {"path": "/root/.agents/doc-kept-newer.md", "sha256": wrong_sha, "passages": ["keep me too"]},
                    {"path": "/root/.agents/doc-changed.md", "sha256": sha_kept_newer, "passages": ["old words"]},
                ],
            },
            {
                "id": "o-kept-changed-newer-changed",
                "files": [
                    {"path": "/root/workspace/platforms/lifecycle-platform/doc-kept.md", "sha256": wrong_sha, "passages": ["keep me"]},
                    {"path": "/root/.agents/doc-changed-newer.md", "sha256": wrong_sha, "passages": ["missing text"]},
                ],
            },
            {
                "id": "p-missing-changed",
                "files": [
                    {"path": "/root/.agents/no-such-file.md", "sha256": wrong_sha, "passages": []},
                    {"path": "/root/.agents/doc-changed.md", "sha256": wrong_sha, "passages": ["old words"]},
                ],
            },
            {
                "id": "q-missing-same",
                "files": [
                    {"path": "/root/.agents/no-such-file.md", "sha256": wrong_sha, "passages": []},
                    {"path": "/root/.agents/doc-same.md", "sha256": sha_same, "passages": ["alpha line"]},
                ],
            },
        ]
        all_units = sorted(p.name for p in (REPO_ROOT / "deploy").iterdir() if p.is_file() and p.name.endswith((".service", ".timer")))
        all_wfs = sorted(p.name for p in (REPO_ROOT / ".github/workflows").iterdir() if p.is_file() and p.name.endswith(".yml"))
        self.assertGreaterEqual(len(all_units), 2)
        self.assertGreaterEqual(len(all_wfs), 1)
        src_file = self._write_sources_json(
            self.root / "sources.json",
            items,
            units=all_units[:-2] + ["not-a-real-unit.service"],
            workflows=all_wfs[:-1] + ["extra.yml"],
        )

        # Without the options, neither file is read and both members are null.
        res_none = self.run_cli(["collect", "--state", str(self.root / "st-none"), "--now", READ_AT])
        self.assertEqual(res_none.returncode, 0, res_none.stderr)
        inp_none = json.loads(res_none.stdout)
        self.assertIsNone(inp_none["explanations"])
        self.assertIsNone(inp_none["levels"])
        _, rec_none = self.project(inp_none)
        self.assertIsNone(rec_none["explained"])
        self.assertIsNone(rec_none["unexplained"])
        self.assertEqual(rec_none["road"], {"check_s": None, "check_since": None, "looks": None, "repairs": None})

        # With --explanations, run writes a valid record with explained + unexplained.
        res = self.run_cli([
            "run", "--state", str(self.state), "--out", str(self.out),
            "--now", READ_AT, "--explanations", str(src_file),
        ])
        self.assertEqual((res.returncode, res.stderr), (0, ""))
        rec = json.loads(self.out.read_text(encoding="utf-8"))
        chk = self.run_cli(["check", str(self.out)])
        self.assertEqual((chk.returncode, chk.stdout, chk.stderr), (0, "", ""))

        got = {it["id"]: (it["state"], it["since"]) for it in rec["explained"]}
        self.assertEqual([it["id"] for it in rec["explained"]], sorted(got))
        self.assertNotIn("i-empty-files", got)
        self.assertEqual(got["z-same"], ("same", None))
        self.assertEqual(got["a-same-empty-passages"], ("same", None))
        self.assertEqual(got["b-kept"], ("kept", "2026-12-25T09:00:00Z"))
        self.assertEqual(got["c-changed"], ("changed", "2026-12-25T10:00:00Z"))
        self.assertEqual(got["d-miss-absent"], ("missing", None))
        self.assertEqual(got["e-miss-big"], ("missing", None))
        self.assertEqual(got["f-miss-dir"], ("missing", None))
        self.assertEqual(got["g-miss-outside"], ("missing", None))
        self.assertEqual(got["h-miss-rel"], ("missing", None))
        self.assertEqual(got["m-same-kept"], ("kept", "2026-12-25T09:00:00Z"))
        self.assertEqual(got["n-kept-changed-newer-kept"], ("changed", "2026-12-25T15:00:00Z"))
        self.assertEqual(got["o-kept-changed-newer-changed"], ("changed", "2026-12-25T16:00:00Z"))
        self.assertEqual(got["p-missing-changed"], ("missing", "2026-12-25T10:00:00Z"))
        self.assertEqual(got["q-missing-same"], ("missing", None))
        self.assertEqual(rec["unexplained"], {"units": 2, "workflows": 1})

    # spec: specs/ap/observatory.md#R25
    def test_explanations_symlink_escape_and_cross_root(self) -> None:
        outside_abs = self.root / "outside-secret.txt"
        outside_abs.write_bytes(b"secret\n")
        outside_rel, sha_rel = self._write_explain_file("etc/outside-rel.txt", b"rel\n")
        _, sha_sib = self._write_explain_file("root/.agents-extra/sib.txt", b"sib\n")
        inside_other, sha_other = self._write_explain_file(
            "root/workspace/platforms/lifecycle-platform/real.md", b"ok content\n"
        )
        agents_dir = self.fs_root / "root/.agents"
        agents_dir.mkdir(parents=True, exist_ok=True)
        (agents_dir / "link-abs").symlink_to(outside_abs)
        (agents_dir / "link-rel").symlink_to(os.path.relpath(outside_rel, agents_dir))
        (agents_dir / "link-sib").symlink_to(self.fs_root / "root/.agents-extra/sib.txt")
        (agents_dir / "link-cross").symlink_to(inside_other)
        src_file = self._write_sources_json(
            self.root / "sources-links.json",
            [
                {"id": "link-abs", "files": [{"path": "/root/.agents/link-abs", "sha256": hashlib.sha256(b"secret\n").hexdigest(), "passages": ["secret"]}]},
                {"id": "link-rel", "files": [{"path": "/root/.agents/link-rel", "sha256": sha_rel, "passages": ["rel"]}]},
                {"id": "link-sib", "files": [{"path": "/root/.agents/link-sib", "sha256": sha_sib, "passages": ["sib"]}]},
                {"id": "link-cross", "files": [{"path": "/root/.agents/link-cross", "sha256": sha_other, "passages": ["ok content"]}]},
            ],
        )
        res = self.run_cli([
            "collect", "--state", str(self.state), "--now", READ_AT, "--explanations", str(src_file),
        ])
        self.assertEqual((res.returncode, res.stderr), (0, ""))
        _, rec = self.project(json.loads(res.stdout))
        got = {it["id"]: (it["state"], it["since"]) for it in rec["explained"]}
        self.assertEqual(got, {
            "link-abs": ("missing", None),
            "link-cross": ("same", None),
            "link-rel": ("missing", None),
            "link-sib": ("missing", None),
        })

    # spec: specs/ap/observatory.md#R25
    # spec: specs/ap/observatory.md#R27
    def test_explanations_oversize_and_invalid_forms_give_null(self) -> None:
        _, sha_ok = self._write_explain_file("root/.agents/f.md", b"ok\n")
        good_file = {"path": "/root/.agents/f.md", "sha256": sha_ok, "passages": ["ok"]}
        bad_cases: list[tuple[str, str]] = [
            ("bad-json", "{nope"),
            ("array", "[]"),
            ("wrong-v", json.dumps({"v": "observatory-sources/v2", "checked_at": READ_AT, "items": [], "known": {"units": [], "workflows": []}})),
            ("bad-time", json.dumps({"v": "observatory-sources/v1", "checked_at": "bad", "items": [], "known": {"units": [], "workflows": []}})),
            ("extra-top", json.dumps({"v": "observatory-sources/v1", "checked_at": READ_AT, "items": [], "known": {"units": [], "workflows": []}, "extra": 1})),
            ("bad-known", json.dumps({"v": "observatory-sources/v1", "checked_at": READ_AT, "items": [], "known": {"units": [1], "workflows": []}})),
            ("61-items", json.dumps({"v": "observatory-sources/v1", "checked_at": READ_AT, "items": [{"id": f"i-{n}", "files": []} for n in range(61)], "known": {"units": [], "workflows": []}})),
            ("21-files", json.dumps({"v": "observatory-sources/v1", "checked_at": READ_AT, "items": [{"id": "i-1", "files": [good_file] * 21}], "known": {"units": [], "workflows": []}})),
            ("11-passages", json.dumps({"v": "observatory-sources/v1", "checked_at": READ_AT, "items": [{"id": "i-1", "files": [{"path": "/root/.agents/f.md", "sha256": sha_ok, "passages": ["ok"] * 11}]}], "known": {"units": [], "workflows": []}})),
            ("bad-id", json.dumps({"v": "observatory-sources/v1", "checked_at": READ_AT, "items": [{"id": "Bad_ID", "files": [good_file]}], "known": {"units": [], "workflows": []}})),
            ("dup-id", json.dumps({"v": "observatory-sources/v1", "checked_at": READ_AT, "items": [{"id": "dup", "files": [good_file]}, {"id": "dup", "files": [good_file]}], "known": {"units": [], "workflows": []}})),
            ("bad-sha", json.dumps({"v": "observatory-sources/v1", "checked_at": READ_AT, "items": [{"id": "i-1", "files": [{"path": "/root/.agents/f.md", "sha256": "abc", "passages": ["ok"]}]}], "known": {"units": [], "workflows": []}})),
            ("bad-passage", json.dumps({"v": "observatory-sources/v1", "checked_at": READ_AT, "items": [{"id": "i-1", "files": [{"path": "/root/.agents/f.md", "sha256": sha_ok, "passages": [123]}]}], "known": {"units": [], "workflows": []}})),
            ("oversize", "x" * 1_000_001),
        ]
        # Absent file.
        res_abs = self.run_cli(["collect", "--state", str(self.root / "st-abs"), "--now", READ_AT, "--explanations", str(self.root / "missing.json")])
        self.assertEqual((res_abs.returncode, res_abs.stderr), (0, ""))
        _, rec_abs = self.project(json.loads(res_abs.stdout))
        self.assertIsNone(rec_abs["explained"])
        self.assertIsNone(rec_abs["unexplained"])

        for label, body in bad_cases:
            with self.subTest(case=label):
                p = self.root / f"src-{label}.json"
                p.write_text(body, encoding="utf-8")
                res = self.run_cli(["collect", "--state", str(self.root / f"st-{label}"), "--now", READ_AT, "--explanations", str(p)])
                self.assertEqual((res.returncode, res.stderr), (0, ""))
                inp = json.loads(res.stdout)
                self.assertIsNone(inp["explanations"], label)
                _, rec = self.project(inp)
                self.assertIsNone(rec["explained"], label)
                self.assertIsNone(rec["unexplained"], label)

        # Valid empty items list produces [] (not null) and real unexplained counts.
        empty_p = self._write_sources_json(self.root / "src-empty.json", [])
        res_e = self.run_cli(["collect", "--state", str(self.root / "st-empty"), "--now", READ_AT, "--explanations", str(empty_p)])
        self.assertEqual((res_e.returncode, res_e.stderr), (0, ""))
        _, rec_e = self.project(json.loads(res_e.stdout))
        self.assertEqual(rec_e["explained"], [])
        self.assertIsInstance(rec_e["unexplained"]["units"], int)
        self.assertIsInstance(rec_e["unexplained"]["workflows"], int)

    # spec: specs/ap/observatory.md#R26
    def test_levels_ci_state_file_calculation_and_failures(self) -> None:
        repo_key = "park-kyungchan/lifecycle-platform"
        base_ts = "2026-12-25T10:00:00Z"

        def run_row(run_id: int, mins: int, jobs: dict, *, at: str | None = None) -> dict:
            return {"run": run_id, "at": at if at is not None else at_offset(base_ts, minutes=mins), "jobs": jobs}

        def levels_doc(
            runs: list,
            *,
            read_at: str | None = None,
            version: object = 1,
            repo: str | None = repo_key,
            extra_repos: dict | None = None,
            extra_repo_fields: dict | None = None,
        ) -> dict:
            repos: dict = dict(extra_repos or {})
            if repo is not None:
                entry: dict = {
                    "read_at": read_at if read_at is not None else at_offset(READ_AT, minutes=-10),
                    "generation": 1,
                    "asked": False,
                    "runs": runs,
                    "levels": {},
                }
                if extra_repo_fields:
                    entry.update(extra_repo_fields)
                repos[repo] = entry
            return {"version": version, "repositories": repos}

        def collect_with(label: str, body: str | None) -> tuple[dict, dict]:
            p = self.root / f"levels-{label}.json"
            if body is not None:
                p.write_text(body, encoding="utf-8")
            r = self.run_cli(["collect", "--state", str(self.root / f"st-lv-{label}"), "--now", READ_AT, "--levels", str(p)])
            self.assertEqual((r.returncode, r.stderr), (0, ""), label)
            inp = json.loads(r.stdout)
            _, rec = self.project(inp)
            return inp, rec

        # Longest CI/<job> (not the sum), other workflows ignored, no extra text leaks into inputs or record.
        sentinel_job = f"UNIQUE-JOB-{SENTINEL_EMAIL}"
        sentinel_repo = f"other-org/{SENTINEL_SENTENCE}"
        sentinel_level = f"LEVEL-{SENTINEL_PATH}"
        rich_runs = [
            run_row(1, 1, {"CI/rust": 120, "CI/lint": 45, "CI/test": 80, f"Other/{sentinel_job}": 900, "CI-extra/slow": 999}),
            run_row(2, 2, {"CI/rust": 100, "CI/lint": 50}),
            run_row(3, 3, {"CI/rust": 140, "CI/test": 90}),
            run_row(4, 4, {"CI/rust": 110, "CI/lint": 20}),
            run_row(5, 5, {"CI/rust": 130}),
            run_row(6, 6, {"Other/only": 777}),
            run_row(7, 7, {}),
        ]
        rich_doc = levels_doc(
            rich_runs,
            extra_repos={sentinel_repo: {"read_at": READ_AT, "generation": 1, "runs": [run_row(99, 1, {"CI/rust": 9999})], "levels": {}}},
            extra_repo_fields={"levels": {f"CI/{sentinel_level}": {"base": 10, "since": base_ts, "over": False}}},
        )
        p_rich = self.root / "levels-rich.json"
        p_rich.write_text(json.dumps(rich_doc), encoding="utf-8")
        res_rich = self.run_cli(["collect", "--state", str(self.state), "--now", READ_AT, "--levels", str(p_rich)])
        self.assertEqual((res_rich.returncode, res_rich.stderr), (0, ""))
        raw_rec, rec_rich = self.project(json.loads(res_rich.stdout))
        self.assertEqual(rec_rich["road"], {"check_s": 120, "check_since": None, "looks": None, "repairs": None})
        combined = res_rich.stdout + res_rich.stderr + raw_rec.stdout + raw_rec.stderr
        for leaked in (repo_key, "CI/rust", "CI/lint", "CI/test", "Other/", "CI-extra/", sentinel_job, sentinel_repo, sentinel_level, SENTINEL_EMAIL, SENTINEL_SENTENCE, SENTINEL_PATH):
            self.assertNotIn(leaked, combined, f"leaked {leaked!r}")

        # Odd (5) vs even (6 -> lower middle) medians with unsorted rows; 4 rows (plus non-CI rows) -> null.
        odd_runs = [run_row(i + 1, i, {"CI/a": s}) for i, s in enumerate((50, 10, 40, 20, 30))]
        _, rec_odd = collect_with("odd-5", json.dumps(levels_doc(odd_runs)))
        self.assertEqual(rec_odd["road"]["check_s"], 30)
        even_runs = [run_row(i + 1, i, {"CI/a": s}) for i, s in enumerate((60, 10, 50, 20, 40, 30))]
        inp_even, rec_even = collect_with("even-6", json.dumps(levels_doc(even_runs)))
        self.assertEqual(inp_even["levels"], {"at": at_offset(READ_AT, minutes=-10), "check_s": 30, "check_since": None})
        self.assertEqual(rec_even["road"]["check_s"], 30)
        four_runs = [run_row(i + 1, i, {"CI/a": s}) for i, s in enumerate((10, 20, 30, 40))] + [
            run_row(10, 10, {"Other/a": 99}),
            run_row(11, 11, {}),
            run_row(12, 12, {"CI/": 55}),
        ]
        inp_four, rec_four = collect_with("four", json.dumps(levels_doc(four_runs)))
        self.assertIsNone(inp_four["levels"])
        self.assertEqual((rec_four["road"]["check_s"], rec_four["road"]["check_since"]), (None, None))

        # Only the newest 20 CI rows count (by at then run); non-CI rows do not consume the 20.
        # 21 rows: oldest=500, middle 10=200, newest 10=100 -> top 20 give index 9 == 100 (all 21 or oldest 20 give 200).
        twenty_one_by_at = (
            [run_row(1, 0, {"CI/a": 500})]
            + [run_row(i, i - 1, {"CI/a": 200}) for i in range(2, 12)]
            + [run_row(i, i - 1, {"CI/a": 100}) for i in range(12, 22)]
        )
        _, rec_20_at = collect_with("newest-20-at", json.dumps(levels_doc(twenty_one_by_at)))
        self.assertEqual(rec_20_at["road"]["check_s"], 100)
        # 11 older=200 + 9 newer=100 + 5 newest Other/x -> index 9 == 200 (if Other/x consumed slots, 15 rows give 100).
        non_ci_skipped = (
            [run_row(i, i, {"CI/a": 200}) for i in range(1, 12)]
            + [run_row(i, i, {"CI/a": 100}) for i in range(12, 21)]
            + [run_row(i, i, {"Other/x": 500}) for i in range(21, 26)]
        )
        _, rec_non_ci = collect_with("non-ci-skipped", json.dumps(levels_doc(non_ci_skipped)))
        self.assertEqual(rec_non_ci["road"]["check_s"], 200)
        # With tied timestamps, higher run id is newer: run 1=500 dropped -> top 20 give index 9 == 100.
        tied_ts = "2026-12-25T12:00:00Z"
        twenty_one_by_run = (
            [run_row(1, 0, {"CI/a": 500}, at=tied_ts)]
            + [run_row(i, 0, {"CI/a": 200}, at=tied_ts) for i in range(2, 12)]
            + [run_row(i, 0, {"CI/a": 100}, at=tied_ts) for i in range(12, 22)]
        )
        _, rec_20_run = collect_with("newest-20-run", json.dumps(levels_doc(twenty_one_by_run)))
        self.assertEqual(rec_20_run["road"]["check_s"], 100)

        # Size boundary: 1,000,000 bytes allowed; 1,000,001 bytes yields null.
        raw_ok = json.dumps(levels_doc(odd_runs))
        inp_1m, rec_1m = collect_with("size-1m", raw_ok + (" " * (1_000_000 - len(raw_ok))))
        self.assertIsNotNone(inp_1m["levels"])
        self.assertEqual(rec_1m["road"]["check_s"], 30)
        inp_over, rec_over = collect_with("size-over", raw_ok + (" " * (1_000_001 - len(raw_ok))))
        self.assertIsNone(inp_over["levels"])
        self.assertIsNone(rec_over["road"]["check_s"])

        # read_at: exactly 26h old is kept; 27h old and in the future give null.
        for label, delta_kw, exp in (
            ("26h", {"hours": -26}, 30),
            ("27h", {"hours": -27}, None),
            ("future-1s", {"seconds": 1}, None),
            ("future-1h", {"hours": 1}, None),
        ):
            with self.subTest(age=label):
                inp_a, rc_a = collect_with(f"age-{label}", json.dumps(levels_doc(odd_runs, read_at=at_offset(READ_AT, **delta_kw))))
                self.assertIsNotNone(inp_a["levels"])
                self.assertEqual((rc_a["road"]["check_s"], rc_a["road"]["check_since"]), (exp, None))

        # Absent, malformed, old form, version 2 / bool, absent repo, and broken rows all yield null.
        good_five = [run_row(i + 1, i + 10, {"CI/a": 100}) for i in range(5)]
        bad_cases: list[tuple[str, str | None]] = [
            ("absent", None),
            ("bad-json", "{bad"),
            ("old-form", json.dumps({
                "at": at_offset(READ_AT, minutes=-10),
                "steps": [{"repository": "r", "step": "ci_wall_rust_s", "n": 5, "median_s": 123, "level_s": 120, "level_since": base_ts}],
            })),
            ("version-2", json.dumps(levels_doc(good_five, version=2))),
            ("version-bool", json.dumps(levels_doc(good_five, version=True))),
            ("repo-absent", json.dumps(levels_doc(good_five, repo="other/repo"))),
            ("bad-read-at", json.dumps(levels_doc(good_five, read_at="nope"))),
            ("naive-read-at", json.dumps(levels_doc(good_five, read_at="2026-12-26T03:00:00"))),
            ("runs-not-list", json.dumps(levels_doc({}, repo=repo_key))),  # type: ignore[arg-type]
            ("row-not-dict", json.dumps(levels_doc(good_five + ["bad"]))),
            ("row-bad-at", json.dumps(levels_doc(good_five + [run_row(99, 99, {"CI/a": 10}, at="nope")]))),
            ("row-naive-at", json.dumps(levels_doc(good_five + [run_row(99, 99, {"CI/a": 10}, at="2026-12-25T10:00:00")]))),
            ("row-neg-run", json.dumps(levels_doc(good_five + [run_row(-1, 99, {"CI/a": 10})]))),
            ("row-bool-run", json.dumps(levels_doc(good_five + [{"run": True, "at": base_ts, "jobs": {"CI/a": 10}}]))),
            ("row-jobs-not-dict", json.dumps(levels_doc(good_five + [run_row(99, 99, [])]))),  # type: ignore[arg-type]
            ("job-zero", json.dumps(levels_doc(good_five + [run_row(99, 99, {"CI/a": 0})]))),
            ("job-neg", json.dumps(levels_doc(good_five + [run_row(99, 99, {"CI/a": -5})]))),
            ("job-float", json.dumps(levels_doc(good_five + [run_row(99, 99, {"CI/a": 12.5})]))),
            ("job-bool-true", json.dumps(levels_doc(good_five + [run_row(99, 99, {"CI/a": True})]))),
            ("job-bool-false", json.dumps(levels_doc(good_five + [run_row(99, 99, {"CI/a": False})]))),
            ("job-str", json.dumps(levels_doc(good_five + [run_row(99, 99, {"CI/a": "10"})]))),
            ("other-job-zero", json.dumps(levels_doc(good_five + [run_row(99, 99, {"Other/x": 0})]))),
            ("old-row-broken", json.dumps(levels_doc([run_row(0, 0, {"CI/a": 0})] + [run_row(i + 10, i + 10, {"CI/a": 100}) for i in range(20)]))),
        ]
        for label, body in bad_cases:
            with self.subTest(case=label):
                inp_b, rc_b = collect_with(f"bad-{label}", body)
                self.assertIsNone(inp_b["levels"], label)
                self.assertEqual((rc_b["road"]["check_s"], rc_b["road"]["check_since"]), (None, None), label)

    # spec: specs/ap/observatory.md#R26
    def test_road_41_first_looks_keeps_newest_40(self) -> None:
        log = []
        base = "2026-12-25T02:00:00Z"
        # Oldest round-1 review (#0) is repair; among #1..#40 exactly 5 are repair.
        repair_indices = {0, 2, 10, 20, 30, 40}
        for i in range(41):
            t_start = at_offset(base, minutes=i * 2)
            t_end = at_offset(base, minutes=i * 2 + 1)
            rk = f"rv-{i:02d}"
            verdict = "repair" if i in repair_indices else ("abandoned" if i == 5 else "accept")
            log.append(make_log_row(f"s-{i:02d}", t_start, "start_unit_review", keys={"review": rk}, p={"intent": "w1", "model": "opus", "repository": "o/r", "pull_request": i + 1}))
            log.append(make_log_row(f"c-{i:02d}", t_end, "close_unit_review", p={"review": rk, "verdict": verdict}))
        # Round-2 repair, unfinished review, and review without PR must not count.
        log.append(make_log_row("s-r2", at_offset(base, minutes=200), "start_unit_review", keys={"review": "rv-r2"}, p={"intent": "w1", "model": "opus", "repository": "o/r", "pull_request": 1}))
        log.append(make_log_row("c-r2", at_offset(base, minutes=201), "close_unit_review", p={"review": "rv-r2", "verdict": "repair"}))
        log.append(make_log_row("s-open", at_offset(base, minutes=210), "start_unit_review", keys={"review": "rv-open"}, p={"intent": "w1", "model": "opus", "repository": "o/r", "pull_request": 99}))
        log.append(make_log_row("s-nopr", at_offset(base, minutes=220), "start_unit_review", keys={"review": "rv-nopr"}, p={"intent": "w1", "model": "opus", "repository": "o/r"}))
        log.append(make_log_row("c-nopr", at_offset(base, minutes=221), "close_unit_review", p={"review": "rv-nopr", "verdict": "repair"}))
        log.append(make_log_row("s-badv", at_offset(base, minutes=230), "start_unit_review", keys={"review": "rv-badv"}, p={"intent": "w1", "model": "opus", "repository": "o/r", "pull_request": 100}))
        log.append(make_log_row("c-badv", at_offset(base, minutes=231), "close_unit_review", p={"review": "rv-badv", "verdict": "other"}))

        _, rec = self.project(make_inputs(intents=[make_intent("w1")], log=log))
        self.assertEqual(rec["road"]["looks"], 40)
        self.assertEqual(rec["road"]["repairs"], 5)

    # spec: specs/ap/observatory.md#R28
    # spec: specs/ap/observatory.md#R26
    # spec: specs/ap/observatory.md#R20
    # spec: specs/ap/observatory.md#R2
    def test_old_record_passes_check_and_new_members_enforce_schema_and_r20(self) -> None:
        old_rec = make_valid_record()
        for k in ("explained", "road", "unexplained"):
            self.assertNotIn(k, old_rec)
        old_p = self.root / "old-rec.json"
        old_p.write_text(json.dumps(old_rec), encoding="utf-8")
        chk = self.run_cli(["check", str(old_p)])
        self.assertEqual((chk.returncode, chk.stdout, chk.stderr), (0, "", ""))

        # Null values also pass check.
        null_rec = {**old_rec, "explained": None, "road": None, "unexplained": None}
        null_p = self.root / "null-rec.json"
        null_p.write_text(json.dumps(null_rec), encoding="utf-8")
        chk_n = self.run_cli(["check", str(null_p)])
        self.assertEqual((chk_n.returncode, chk_n.stdout, chk_n.stderr), (0, "", ""))

        # Closed objects reject extra properties; safety rules reject bad ids.
        # Note: _validate_node reports `any_of@/<field>` when every branch of an `anyOf` fails.
        mod = self._mod()
        bad_cases = [
            ("explained", {**old_rec, "explained": [{"id": "ok-1", "state": "same", "since": None, "extra": 1}]}, "any_of@/explained", "extra@/explained/0/extra"),
            ("road", {**old_rec, "road": {"check_s": 1, "check_since": None, "looks": 1, "repairs": 0, "extra": 1}}, "any_of@/road", "extra@/road/extra"),
            ("unexplained", {**old_rec, "unexplained": {"units": 0, "workflows": 0, "extra": 1}}, "any_of@/unexplained", "extra@/unexplained/extra"),
            ("explained", {**old_rec, "explained": [{"id": SENTINEL_HEX40, "state": "same", "since": None}]}, "any_of@/explained", "hex_run@/explained/0/id"),
            ("explained", {**old_rec, "explained": [{"id": "ok-1", "state": "unknown", "since": None}]}, "any_of@/explained", "enum@/explained/0/state"),
            ("explained", {**old_rec, "explained": [{"id": f"i-{n}", "state": "same", "since": None} for n in range(61)]}, "any_of@/explained", "max_items@/explained"),
        ]
        for idx, (field, doc, exp_cli, exp_inner) in enumerate(bad_cases):
            with self.subTest(fault=exp_inner):
                bp = self.root / f"bad-{idx}.json"
                bp.write_text(json.dumps(doc), encoding="utf-8")
                r = self.run_cli(["check", str(bp)])
                self.assertEqual(r.returncode, 1)
                self.assertEqual(r.stderr.strip(), exp_cli)
                inner: list[str] = []
                mod._validate_node(doc[field], self.schema_data["properties"][field]["anyOf"][0], f"/{field}", inner)
                self.assertIn(exp_inner, inner)

        # project filters out 40-hex id and ignores smuggled path/passage fields (R2, R20).
        inp = make_inputs(
            explanations={
                "items": [
                    {"id": SENTINEL_HEX40, "state": "changed", "since": READ_AT, "path": SENTINEL_PATH, "passages": [SENTINEL_SENTENCE]},
                    {"id": "kept-item", "state": "same", "since": None, "path": SENTINEL_PATH},
                ],
                "unexplained": {"units": 1, "workflows": 2},
            },
            levels={"at": READ_AT, "check_s": 42, "check_since": READ_AT, "repository": SENTINEL_PATH},
        )
        raw, rec = self.project(inp)
        self.assertEqual(rec["explained"], [{"id": "kept-item", "state": "same", "since": None}])
        self.assertEqual(rec["unexplained"], {"units": 1, "workflows": 2})
        self.assertEqual(rec["road"]["check_s"], 42)
        self.assertIsNone(rec["road"]["check_since"])
        self.assertNotIn(SENTINEL_PATH, raw.stdout)
        self.assertNotIn(SENTINEL_SENTENCE, raw.stdout)
        self.assertNotIn(SENTINEL_HEX40, raw.stdout)

    # spec: specs/ap/observatory.md#R25
    def test_no_path_hash_or_passage_reaches_inputs_record_or_stderr(self) -> None:
        passage_secret = f"UNIQUE-PASSAGE-{SENTINEL_SENTENCE}-{SENTINEL_HANGUL}"
        path_secret = "/root/.agents/unique-secret-dir/unique-secret-file.md"
        _, real_sha = self._write_explain_file(
            path_secret, f"different body {SENTINEL_EMAIL}\n".encode("utf-8"), "2026-12-25T12:00:00Z"
        )
        src_file = self._write_sources_json(
            self.root / "sources-leak.json",
            [
                {"id": "check-changed", "files": [{"path": path_secret, "sha256": real_sha, "passages": [passage_secret]}]},
                {"id": "check-missing", "files": [{"path": "/root/.agents/absent-secret-path.md", "sha256": "a" * 64, "passages": ["absent-passage-xyz"]}]},
            ],
        )
        res_c = self.run_cli([
            "collect", "--state", str(self.state), "--now", READ_AT, "--explanations", str(src_file),
        ])
        self.assertEqual(res_c.returncode, 0)
        res_r = self.run_cli([
            "run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT, "--explanations", str(src_file),
        ])
        self.assertEqual(res_r.returncode, 0)
        rec_raw = self.out.read_text(encoding="utf-8")
        combined = res_c.stdout + res_c.stderr + res_r.stdout + res_r.stderr + rec_raw
        for secret in (
            passage_secret,
            "UNIQUE-PASSAGE",
            path_secret,
            "unique-secret-dir",
            "absent-secret-path.md",
            "absent-passage-xyz",
            real_sha,
            "a" * 64,
            SENTINEL_HANGUL,
            SENTINEL_EMAIL,
        ):
            self.assertNotIn(secret, combined, f"leaked {secret!r}")

    # spec: specs/ap/observatory.md#R25
    # spec: specs/ap/observatory.md#R26
    def test_explanations_and_levels_fifo_and_bad_paths(self) -> None:
        agents_dir = self.fs_root / "root/.agents"
        agents_dir.mkdir(parents=True, exist_ok=True)
        explain_fifo = agents_dir / "a-pipe"
        os.mkfifo(explain_fifo)
        (agents_dir / "link-to-pipe").symlink_to(explain_fifo)

        bad_items = [
            {"id": "fifo-direct", "files": [{"path": "/root/.agents/a-pipe", "sha256": "a" * 64, "passages": []}]},
            {"id": "fifo-symlink", "files": [{"path": "/root/.agents/link-to-pipe", "sha256": "a" * 64, "passages": []}]},
            {"id": "path-nul", "files": [{"path": "/root/.agents/bad\x00name", "sha256": "a" * 64, "passages": []}]},
            {"id": "path-surrogate-hi", "files": [{"path": "/root/.agents/bad\ud800name", "sha256": "a" * 64, "passages": []}]},
            {"id": "path-surrogate-lo", "files": [{"path": "/root/.agents/bad\udc80name", "sha256": "a" * 64, "passages": []}]},
        ]
        src_file = self._write_sources_json(self.root / "sources-bad-paths.json", bad_items)
        res = self.run_cli(
            ["collect", "--state", str(self.root / "st-bad-paths"), "--now", READ_AT, "--explanations", str(src_file)],
            timeout=5,
        )
        self.assertEqual((res.returncode, res.stderr), (0, ""))
        _, rec = self.project(json.loads(res.stdout))
        got = {it["id"]: (it["state"], it["since"]) for it in rec["explained"]}
        self.assertEqual(
            got,
            {
                "fifo-direct": ("missing", None),
                "fifo-symlink": ("missing", None),
                "path-nul": ("missing", None),
                "path-surrogate-hi": ("missing", None),
                "path-surrogate-lo": ("missing", None),
            },
        )

        # Passing a FIFO directly as --explanations or --levels must not block and yields null.
        exp_fifo = self.root / "exp.fifo"
        lv_fifo = self.root / "lv.fifo"
        os.mkfifo(exp_fifo)
        os.mkfifo(lv_fifo)
        res_f = self.run_cli(
            [
                "collect", "--state", str(self.root / "st-fifos"), "--now", READ_AT,
                "--explanations", str(exp_fifo), "--levels", str(lv_fifo),
            ],
            timeout=5,
        )
        self.assertEqual((res_f.returncode, res_f.stderr), (0, ""))
        inp_f = json.loads(res_f.stdout)
        self.assertIsNone(inp_f["explanations"])
        self.assertIsNone(inp_f["levels"])
        _, rec_f = self.project(inp_f)
        self.assertIsNone(rec_f["explained"])
        self.assertIsNone(rec_f["unexplained"])
        self.assertEqual(rec_f["road"], {"check_s": None, "check_since": None, "looks": None, "repairs": None})

        # Direct helper checks for FIFO, NUL, and lone surrogate paths (no exception/traceback).
        mod = self._mod()
        old_root = os.environ.get("AP_OBSERVATORY_ROOT")
        os.environ["AP_OBSERVATORY_ROOT"] = str(self.fs_root)
        try:
            real_roots = tuple(os.path.realpath(mod.root_path(r)) for r in mod.EXPLAIN_ROOTS)
            for bad_fp in (
                "/root/.agents/a-pipe",
                "/root/.agents/bad\x00name",
                "/root/.agents/bad\ud800name",
                "/root/.agents/bad\udc80name",
            ):
                with self.subTest(explained_path=repr(bad_fp)):
                    self.assertIsNone(mod._read_explained_file(bad_fp, real_roots))
        finally:
            if old_root is None:
                os.environ.pop("AP_OBSERVATORY_ROOT", None)
            else:
                os.environ["AP_OBSERVATORY_ROOT"] = old_root
        for bad_json_p in (str(exp_fifo), str(self.root / "bad\x00.json"), str(self.root / "bad\ud800.json"), str(self.root / "bad\udc80.json")):
            with self.subTest(json_path=repr(bad_json_p)):
                self.assertIsNone(mod.load_json_bounded(bad_json_p, 1024))

    # spec: specs/ap/observatory.md#R26
    def test_levels_overflow_timestamps_and_deep_nesting_give_null(self) -> None:
        mod = self._mod()
        overflow_hi = "9999-12-31T23:59:59-01:00"
        overflow_lo = "0001-01-01T00:00:00+01:00"
        for ts in (overflow_hi, overflow_lo):
            with self.subTest(parse_ts=ts):
                self.assertIsNone(mod.parse_ts(ts))

        deep_path = self.root / "levels-deep.json"
        deep_path.write_text("[" * 100_000, encoding="utf-8")
        self.assertIsNone(mod.load_json_bounded(str(deep_path), mod.MAX_LEVELS_BYTES))

        repo_key = "park-kyungchan/lifecycle-platform"
        base_ts = "2026-12-25T10:00:00Z"
        good_five = [{"run": i + 1, "at": at_offset(base_ts, minutes=i), "jobs": {"CI/a": 100}} for i in range(5)]

        def levels_body(read_at: str, runs: list[dict]) -> str:
            return json.dumps({
                "version": 1,
                "repositories": {
                    repo_key: {
                        "read_at": read_at,
                        "generation": 1,
                        "asked": False,
                        "runs": runs,
                        "levels": {},
                    }
                },
            })

        ok_read_at = at_offset(READ_AT, minutes=-10)
        cases = (
            ("read-at-overflow-hi", levels_body(overflow_hi, good_five)),
            ("read-at-overflow-lo", levels_body(overflow_lo, good_five)),
            ("run-at-overflow-hi", levels_body(ok_read_at, good_five + [{"run": 99, "at": overflow_hi, "jobs": {"CI/a": 10}}])),
            ("run-at-overflow-lo", levels_body(ok_read_at, good_five + [{"run": 99, "at": overflow_lo, "jobs": {"CI/a": 10}}])),
            ("deep-nesting", None),
        )
        for label, body in cases:
            with self.subTest(case=label):
                if body is None:
                    lv_path = deep_path
                else:
                    lv_path = self.root / f"levels-{label}.json"
                    lv_path.write_text(body, encoding="utf-8")
                st = self.root / f"st-{label}"
                res_c = self.run_cli(["collect", "--state", str(st), "--now", READ_AT, "--levels", str(lv_path)])
                self.assertEqual((res_c.returncode, res_c.stderr), (0, ""), label)
                inp = json.loads(res_c.stdout)
                self.assertIsNone(inp["levels"], label)

                out_p = self.out_dir / f"record-{label}.json"
                res_r = self.run_cli(["run", "--state", str(st), "--out", str(out_p), "--now", READ_AT, "--levels", str(lv_path)])
                self.assertEqual((res_r.returncode, res_r.stderr), (0, ""), label)
                rec = json.loads(out_p.read_text(encoding="utf-8"))
                self.assertEqual(rec["road"], {"check_s": None, "check_since": None, "looks": None, "repairs": None}, label)

    # spec: specs/ap/observatory.md#R26
    def test_levels_job_time_bound(self) -> None:
        repo_key = "park-kyungchan/lifecycle-platform"
        base_ts = "2026-12-25T10:00:00Z"
        ok_read_at = at_offset(READ_AT, minutes=-10)

        def levels_body(runs: list[dict]) -> str:
            return json.dumps({
                "version": 1,
                "repositories": {
                    repo_key: {
                        "read_at": ok_read_at,
                        "generation": 1,
                        "asked": False,
                        "runs": runs,
                        "levels": {},
                    }
                },
            })

        def five_rows(secs: int, job: str = "CI/a") -> list[dict]:
            return [{"run": i + 1, "at": at_offset(base_ts, minutes=i), "jobs": {job: secs}} for i in range(5)]

        def five_ci_plus_other(secs: int) -> list[dict]:
            return five_rows(100) + [{"run": 99, "at": at_offset(base_ts, minutes=10), "jobs": {"Other/x": secs}}]

        cases = (
            ("huge-10e400", five_rows(10**400), None),
            ("over-max-604801", five_rows(604_801), None),
            ("at-max-604800", five_rows(604_800), 604_800),
            ("other-over-max-604801", five_ci_plus_other(604_801), None),
            ("other-huge-10e400", five_ci_plus_other(10**400), None),
        )
        for label, runs, exp in cases:
            with self.subTest(case=label):
                lv_path = self.root / f"levels-bound-{label}.json"
                lv_path.write_text(levels_body(runs), encoding="utf-8")
                st = self.root / f"st-bound-{label}"
                res_c = self.run_cli(["collect", "--state", str(st), "--now", READ_AT, "--levels", str(lv_path)])
                self.assertEqual((res_c.returncode, res_c.stderr), (0, ""), label)
                inp = json.loads(res_c.stdout)
                if exp is None:
                    self.assertIsNone(inp["levels"], label)
                else:
                    self.assertEqual(inp["levels"], {"at": ok_read_at, "check_s": exp, "check_since": None}, label)

                out_p = self.out_dir / f"record-bound-{label}.json"
                res_r = self.run_cli(["run", "--state", str(st), "--out", str(out_p), "--now", READ_AT, "--levels", str(lv_path)])
                self.assertEqual((res_r.returncode, res_r.stderr), (0, ""), label)
                rec = json.loads(out_p.read_text(encoding="utf-8"))
                self.assertEqual(rec["road"], {"check_s": exp, "check_since": None, "looks": None, "repairs": None}, label)

        for label, raw_cs, exp in (
            ("zero", 0, None),
            ("huge-10e400", 10**400, None),
            ("over-max-604801", 604_801, None),
            ("at-max-604800", 604_800, 604_800),
            ("min-1", 1, 1),
        ):
            with self.subTest(project_check_s=label):
                inp_p = self.root / f"inputs-check-s-{label}.json"
                inp_p.write_text(
                    json.dumps(make_inputs(levels={"at": ok_read_at, "check_s": raw_cs, "check_since": None})),
                    encoding="utf-8",
                )
                res_p = self.run_cli(["project", "--inputs", str(inp_p)])
                self.assertEqual((res_p.returncode, res_p.stderr), (0, ""), label)
                rec_p = json.loads(res_p.stdout)
                self.assertEqual(rec_p["road"]["check_s"], exp, label)


class TestTimerRest(ObservatoryTestBase):
    _WEEKDAYS = ("Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun")
    _LT_ARGV = [{"argv": ["show", "ap-observatory-record.timer", "-p", "LastTriggerUSec"]}]

    def _systemctl_lt(self, ts: str, weekday: str | None = None) -> str:
        d = parse_iso(ts)
        wd = weekday if weekday is not None else self._WEEKDAYS[d.weekday()]
        return f"LastTriggerUSec={wd} {d.strftime('%Y-%m-%d %H:%M:%S')} UTC\n"

    def _clear_systemctl_calls(self) -> None:
        (self.fixtures / "systemctl-calls.jsonl").unlink(missing_ok=True)

    def _install_mark_ont(self) -> Path:
        mark = self.root / "ont-called.mark"
        orig = self.bin / "ont-real"
        if not orig.exists():
            (self.bin / "ont").rename(orig)
        write_exec(self.bin / "ont", f'#!/bin/sh\necho called >> "{mark}"\nexec "{orig}" "$@"\n')
        return mark

    def _write_valid_out(self, made_at: str, path: Path | None = None) -> Path:
        target = path or self.out
        rec = make_valid_record()
        rec["made_at"] = made_at
        target.write_bytes(self._mod().serialize_record(rec))
        os.chmod(target, 0o600)
        return target

    # spec: specs/ap/observatory.md#R29
    def test_timer_rest_not_due_writes_nothing_and_reads_no_source(self) -> None:
        mark = self._install_mark_ont()
        self.state.mkdir(mode=0o700, parents=True, exist_ok=True)
        (self.state / "log.json").write_text("[]\n", encoding="utf-8")
        (self.state / "sources.json").write_text("{}\n", encoding="utf-8")
        stale_env = {
            **self.env,
            "TRIGGER_UNIT": "other.timer",
            "TRIGGER_TIMER_REALTIME_USEC": "not-a-number",
        }

        for idx, (label, lag_s, age_s, rest_s, weekday, env) in enumerate((
            ("same-second", 0, 0, 3300, None, self.env),
            ("within-rest", 5, 300, 3300, None, self.env),
            ("timer-window-boundary", 10, 300, 3300, None, self.env),
            ("exact-boundary", 0, 3300, 3300, None, self.env),
            ("min-rest-boundary", 0, 1, 1, None, self.env),
            ("max-rest-boundary", 0, 86400, 86400, None, self.env),
            ("weekday-not-checked", 0, 60, 3300, "Mon", self.env),
            ("ignores-stale-trigger-env", 0, 60, 3300, None, stale_env),
        )):
            with self.subTest(case=label):
                now_ts = at_offset(READ_AT, minutes=idx)
                trig_ts = at_offset(now_ts, seconds=-lag_s)
                self.set_systemctl_fixture({"result": "success", "last_trigger": self._systemctl_lt(trig_ts, weekday)})
                self._write_valid_out(at_offset(now_ts, seconds=-age_s))
                old_bytes = self.out.read_bytes()
                old_mtime_ns = self.out.stat().st_mtime_ns
                state_before = {
                    p.name: p.read_bytes()
                    for p in self.state.iterdir()
                    if p.name not in ("lock", "last-trigger")
                }
                mark.unlink(missing_ok=True)
                self._clear_systemctl_calls()

                res = self.run_cli([
                    "run", "--state", str(self.state), "--out", str(self.out),
                    "--now", now_ts, "--timer-rest", str(rest_s),
                ], env=env)
                self.assertEqual((res.returncode, res.stdout, res.stderr), (0, "not due\n", ""))
                self.assertEqual(self.out.read_bytes(), old_bytes)
                self.assertEqual(self.out.stat().st_mtime_ns, old_mtime_ns)
                self.assertEqual(
                    {
                        p.name: p.read_bytes()
                        for p in self.state.iterdir()
                        if p.name not in ("lock", "last-trigger")
                    },
                    state_before,
                )
                lt = self.state / "last-trigger"
                self.assertEqual(lt.read_bytes(), f"{trig_ts}\n".encode("ascii"))
                self.assertEqual(stat.S_IMODE(os.lstat(lt).st_mode), 0o600)
                self.assertFalse(mark.exists(), "ont must not be called when not due")
                self.assertEqual(self.read_calls("ont"), [])
                self.assertEqual(self.read_calls("herdr"), [])
                self.assertEqual(self.read_calls("systemctl"), self._LT_ARGV)
                self.assertEqual(self.read_calls("git"), [])

    # spec: specs/ap/observatory.md#R29
    def test_timer_rest_runs_when_due_future_bad_answer_missing_systemctl_or_bad_out(self) -> None:
        from unittest import mock

        mark = self._install_mark_ont()
        fresh_lt = self._systemctl_lt(READ_AT)
        cases = [
            ("due-by-age", {"last_trigger": fresh_lt}, 3300, "valid", at_offset(READ_AT, seconds=-3301), True),
            ("made-at-future", {"last_trigger": fresh_lt}, 3300, "valid", at_offset(READ_AT, seconds=1), True),
            ("trigger-11s-old", {"last_trigger": self._systemctl_lt(at_offset(READ_AT, seconds=-11))}, 3300, "valid", READ_AT, False),
            ("trigger-future", {"last_trigger": self._systemctl_lt(at_offset(READ_AT, seconds=1))}, 3300, "valid", READ_AT, False),
            ("lt-stdout-empty", {"last_trigger": b""}, 3300, "valid", READ_AT, False),
            ("lt-value-empty", {"last_trigger": "LastTriggerUSec=\n"}, 3300, "valid", READ_AT, False),
            ("lt-na", {"last_trigger": "LastTriggerUSec=n/a\n"}, 3300, "valid", READ_AT, False),
            ("lt-zone-kst", {"last_trigger": "LastTriggerUSec=Sat 2026-12-26 04:00:00 KST\n"}, 3300, "valid", READ_AT, False),
            ("lt-zone-gmt", {"last_trigger": "LastTriggerUSec=Sat 2026-12-26 04:00:00 GMT\n"}, 3300, "valid", READ_AT, False),
            ("lt-zone-offset", {"last_trigger": "LastTriggerUSec=Sat 2026-12-26 04:00:00 +00:00\n"}, 3300, "valid", READ_AT, False),
            ("lt-bad-weekday", {"last_trigger": "LastTriggerUSec=Foo 2026-12-26 04:00:00 UTC\n"}, 3300, "valid", READ_AT, False),
            ("lt-full-weekday", {"last_trigger": "LastTriggerUSec=Saturday 2026-12-26 04:00:00 UTC\n"}, 3300, "valid", READ_AT, False),
            ("lt-lower-weekday", {"last_trigger": "LastTriggerUSec=sat 2026-12-26 04:00:00 UTC\n"}, 3300, "valid", READ_AT, False),
            ("lt-missing-weekday", {"last_trigger": "LastTriggerUSec=2026-12-26 04:00:00 UTC\n"}, 3300, "valid", READ_AT, False),
            ("lt-wrong-prop", {"last_trigger": "NextElapseUSecRealtime=Sat 2026-12-26 04:00:00 UTC\n"}, 3300, "valid", READ_AT, False),
            ("lt-double-space", {"last_trigger": "LastTriggerUSec=Sat  2026-12-26 04:00:00 UTC\n"}, 3300, "valid", READ_AT, False),
            ("lt-trailing-space", {"last_trigger": "LastTriggerUSec=Sat 2026-12-26 04:00:00 UTC \n"}, 3300, "valid", READ_AT, False),
            ("lt-leading-space", {"last_trigger": " LastTriggerUSec=Sat 2026-12-26 04:00:00 UTC\n"}, 3300, "valid", READ_AT, False),
            ("lt-crlf", {"last_trigger": "LastTriggerUSec=Sat 2026-12-26 04:00:00 UTC\r\n"}, 3300, "valid", READ_AT, False),
            ("lt-extra-line", {"last_trigger": "LastTriggerUSec=Sat 2026-12-26 04:00:00 UTC\nResult=success\n"}, 3300, "valid", READ_AT, False),
            ("lt-blank-line", {"last_trigger": "LastTriggerUSec=Sat 2026-12-26 04:00:00 UTC\n\n"}, 3300, "valid", READ_AT, False),
            ("lt-bad-date", {"last_trigger": "LastTriggerUSec=Sat 2026-02-30 04:00:00 UTC\n"}, 3300, "valid", READ_AT, False),
            ("lt-bad-time", {"last_trigger": "LastTriggerUSec=Sat 2026-12-26 24:00:00 UTC\n"}, 3300, "valid", READ_AT, False),
            ("lt-non-ascii", {"last_trigger": b"LastTriggerUSec=\xff\xfe\n"}, 3300, "valid", READ_AT, False),
            ("lt-numeric", {"last_trigger": "LastTriggerUSec=1700000001000000\n"}, 3300, "valid", READ_AT, False),
            ("lt-iso", {"last_trigger": "LastTriggerUSec=2026-12-26T04:00:00Z\n"}, 3300, "valid", READ_AT, False),
            ("systemctl-exit-1", {"last_trigger_fail": True}, 3300, "valid", READ_AT, False),
            ("out-absent", {"last_trigger": fresh_lt}, 3300, "absent", "", True),
            ("out-bad-json", {"last_trigger": fresh_lt}, 3300, "bad-json", "", True),
            ("out-fails-check", {"last_trigger": fresh_lt}, 3300, "bad-schema", "", True),
            ("out-fifo", {"last_trigger": fresh_lt}, 3300, "fifo", "", True),
        ]
        stale_env = {
            **self.env,
            "TRIGGER_UNIT": "ap-observatory-record.timer",
            "TRIGGER_TIMER_REALTIME_USEC": "1700000001000000",
        }
        for label, sc_fix, rest_s, mode, made_at, expect_saved in cases:
            with self.subTest(case=label):
                self.set_systemctl_fixture({"result": "success", **sc_fix})
                st_dir = self.root / f"st-tr-{label}"
                out_p = self.out_dir / f"rec-{label}.json"
                if mode == "valid":
                    self._write_valid_out(made_at, path=out_p)
                elif mode == "bad-json":
                    out_p.write_text("{not json", encoding="utf-8")
                elif mode == "bad-schema":
                    bad = make_valid_record()
                    bad["v"] = "observatory-record/v99"
                    bad["made_at"] = READ_AT
                    out_p.write_text(json.dumps(bad), encoding="utf-8")
                elif mode == "fifo":
                    os.mkfifo(out_p)
                mark.unlink(missing_ok=True)

                res = self.run_cli([
                    "run", "--state", str(st_dir), "--out", str(out_p),
                    "--now", READ_AT, "--timer-rest", str(rest_s),
                ], env=stale_env, timeout=5)
                self.assertEqual((res.returncode, res.stdout, res.stderr), (0, "", ""))
                self.assertTrue(mark.exists(), f"{label} must call ont")
                written = json.loads(out_p.read_text(encoding="utf-8"))
                self.assertEqual(written["made_at"], READ_AT)
                lt = st_dir / "last-trigger"
                if expect_saved:
                    self.assertEqual(lt.read_bytes(), f"{READ_AT}\n".encode("ascii"))
                    self.assertEqual(stat.S_IMODE(os.lstat(lt).st_mode), 0o600)
                else:
                    self.assertFalse(lt.exists())

        # systemctl missing on PATH: runs and writes the record without saving last-trigger.
        no_sc_bin = self.root / "bin-no-sc"
        no_sc_bin.mkdir(parents=True, exist_ok=True)
        for name in ("ont", "herdr", "git"):
            (no_sc_bin / name).symlink_to(self.bin / name)
        cat_bin = shutil.which("cat")
        if cat_bin:
            (no_sc_bin / "cat").symlink_to(cat_bin)
        miss_st = self.root / "st-tr-systemctl-missing"
        miss_out = self.out_dir / "rec-systemctl-missing.json"
        self._write_valid_out(READ_AT, path=miss_out)
        mark.unlink(missing_ok=True)
        res_miss = self.run_cli([
            "run", "--state", str(miss_st), "--out", str(miss_out),
            "--now", READ_AT, "--timer-rest", "3300",
        ], env={**stale_env, "PATH": str(no_sc_bin)}, timeout=5)
        self.assertEqual((res_miss.returncode, res_miss.stdout, res_miss.stderr), (0, "", ""))
        self.assertTrue(mark.exists())
        self.assertFalse((miss_st / "last-trigger").exists())

        # systemctl timeout (run_cmd returns (None, b"")): runs without saving last-trigger.
        to_st = self.root / "st-tr-systemctl-timeout"
        to_out = self.out_dir / "rec-systemctl-timeout.json"
        self._write_valid_out(READ_AT, path=to_out)
        mark.unlink(missing_ok=True)
        mod = self._mod()
        orig_run_cmd = mod.run_cmd

        def timeout_last_trigger(argv: list[str], stdin_bytes: bytes | None = None) -> tuple[int | None, bytes]:
            if argv == ["systemctl", "show", "ap-observatory-record.timer", "-p", "LastTriggerUSec"]:
                return None, b""
            return orig_run_cmd(argv, stdin_bytes)

        out_buf, err_buf = io.StringIO(), io.StringIO()
        with mock.patch.dict(os.environ, stale_env, clear=False), mock.patch.object(
            mod, "run_cmd", side_effect=timeout_last_trigger
        ), redirect_stdout(out_buf), redirect_stderr(err_buf):
            rc = mod.main([
                "run", "--state", str(to_st), "--out", str(to_out),
                "--now", READ_AT, "--timer-rest", "3300",
            ])
        self.assertEqual((rc, out_buf.getvalue(), err_buf.getvalue()), (0, "", ""))
        self.assertTrue(mark.exists())
        self.assertFalse((to_st / "last-trigger").exists())

    # spec: specs/ap/observatory.md#R29
    def test_timer_rest_two_timer_starts_and_manual_runs(self) -> None:
        mark = self._install_mark_ont()
        first_made = at_offset(READ_AT, seconds=-60)
        self._write_valid_out(first_made)
        stale_env = {
            **self.env,
            "TRIGGER_UNIT": "ap-observatory-record.timer",
            "TRIGGER_TIMER_REALTIME_USEC": "1700000001000000",
        }
        t1 = READ_AT
        t2 = at_offset(READ_AT, minutes=5)
        lt = self.state / "last-trigger"

        # Two timer starts 5 minutes apart with the SAME TRIGGER_TIMER_REALTIME_USEC: both not due, last-trigger moves.
        self.set_systemctl_fixture({"result": "success", "last_trigger": self._systemctl_lt(t1)})
        r1 = self.run_cli([
            "run", "--state", str(self.state), "--out", str(self.out),
            "--now", t1, "--timer-rest", "3300",
        ], env=stale_env)
        self.assertEqual((r1.returncode, r1.stdout, r1.stderr), (0, "not due\n", ""))
        self.assertFalse(mark.exists())
        self.assertEqual(json.loads(self.out.read_text(encoding="utf-8"))["made_at"], first_made)
        self.assertEqual(lt.read_bytes(), f"{t1}\n".encode("ascii"))
        self.assertEqual(stat.S_IMODE(os.lstat(lt).st_mode), 0o600)

        self.set_systemctl_fixture({"result": "success", "last_trigger": self._systemctl_lt(t2)})
        r2 = self.run_cli([
            "run", "--state", str(self.state), "--out", str(self.out),
            "--now", t2, "--timer-rest", "3300",
        ], env=stale_env)
        self.assertEqual((r2.returncode, r2.stdout, r2.stderr), (0, "not due\n", ""))
        self.assertFalse(mark.exists())
        self.assertEqual(json.loads(self.out.read_text(encoding="utf-8"))["made_at"], first_made)
        self.assertEqual(lt.read_bytes(), f"{t2}\n".encode("ascii"))
        self.assertEqual(stat.S_IMODE(os.lstat(lt).st_mode), 0o600)

        # Manual run 5 seconds after timer start whose time is saved: runs and moves made_at.
        t2_plus_5s = at_offset(t2, seconds=5)
        r3 = self.run_cli([
            "run", "--state", str(self.state), "--out", str(self.out),
            "--now", t2_plus_5s, "--timer-rest", "3300",
        ], env=stale_env)
        self.assertEqual((r3.returncode, r3.stdout, r3.stderr), (0, "", ""))
        self.assertTrue(mark.exists())
        self.assertEqual(json.loads(self.out.read_text(encoding="utf-8"))["made_at"], t2_plus_5s)

        # Manual run 2 minutes after timer start: runs and leaves last-trigger unchanged.
        mark.unlink(missing_ok=True)
        t2_plus_2m = at_offset(t2, minutes=2)
        r4 = self.run_cli([
            "run", "--state", str(self.state), "--out", str(self.out),
            "--now", t2_plus_2m, "--timer-rest", "3300",
        ], env=stale_env)
        self.assertEqual((r4.returncode, r4.stdout, r4.stderr), (0, "", ""))
        self.assertTrue(mark.exists())
        self.assertEqual(json.loads(self.out.read_text(encoding="utf-8"))["made_at"], t2_plus_2m)
        self.assertEqual(lt.read_bytes(), f"{t2}\n".encode("ascii"))

        # Due timer run saves its time before deciding, so a manual run 5 seconds later still runs.
        due_st = self.root / "st-due-then-manual"
        due_out = self.out_dir / "rec-due-then-manual.json"
        t3 = at_offset(t2, minutes=10)
        t3_plus_5s = at_offset(t3, seconds=5)
        self.set_systemctl_fixture({"result": "success", "last_trigger": self._systemctl_lt(t3)})
        r5 = self.run_cli([
            "run", "--state", str(due_st), "--out", str(due_out),
            "--now", t3, "--timer-rest", "3300",
        ], env=stale_env)
        self.assertEqual((r5.returncode, r5.stdout, r5.stderr), (0, "", ""))
        self.assertEqual((due_st / "last-trigger").read_bytes(), f"{t3}\n".encode("ascii"))
        self.assertEqual(json.loads(due_out.read_text(encoding="utf-8"))["made_at"], t3)
        r6 = self.run_cli([
            "run", "--state", str(due_st), "--out", str(due_out),
            "--now", t3_plus_5s, "--timer-rest", "3300",
        ], env=stale_env)
        self.assertEqual((r6.returncode, r6.stdout, r6.stderr), (0, "", ""))
        self.assertEqual(json.loads(due_out.read_text(encoding="utf-8"))["made_at"], t3_plus_5s)

    # spec: specs/ap/observatory.md#R29
    def test_timer_rest_began_captured_once_at_main_entry(self) -> None:
        from unittest import mock

        mark = self._install_mark_ont()
        self._write_valid_out(at_offset(READ_AT, seconds=-60))
        self.set_systemctl_fixture({"result": "success", "last_trigger": self._systemctl_lt(READ_AT)})
        mod = self._mod()
        orig_datetime = mod.dt.datetime
        base_dt = parse_iso(READ_AT)
        calls = 0

        class _Clock(orig_datetime):
            @classmethod
            def now(cls, tz=None):
                nonlocal calls
                calls += 1
                return base_dt if calls == 1 else base_dt + dt.timedelta(seconds=30)

        out_buf, err_buf = io.StringIO(), io.StringIO()
        with mock.patch.dict(os.environ, self.env, clear=False), mock.patch.object(
            mod.dt, "datetime", _Clock
        ), redirect_stdout(out_buf), redirect_stderr(err_buf):
            rc = mod.main([
                "run", "--state", str(self.state), "--out", str(self.out),
                "--timer-rest", "3300",
            ])
        self.assertEqual((rc, out_buf.getvalue(), err_buf.getvalue()), (0, "not due\n", ""))
        self.assertEqual(calls, 1)
        self.assertFalse(mark.exists())
        self.assertEqual((self.state / "last-trigger").read_bytes(), f"{READ_AT}\n".encode("ascii"))

    # spec: specs/ap/observatory.md#R29
    def test_timer_rest_old_broken_link_or_non_regular_last_trigger(self) -> None:
        mark = self._install_mark_ont()
        self.set_systemctl_fixture({"result": "success", "last_trigger": self._systemctl_lt(READ_AT)})
        first_made = at_offset(READ_AT, seconds=-60)
        for label, kind, payload in (
            ("old-form-number", "file", b"1700000001000000\n"),
            ("broken-text", "file", b"not-a-timestamp\n"),
            ("broken-empty", "file", b""),
            ("broken-utf8", "file", b"\xff\xfe\n"),
            ("broken-offset", "file", b"2026-12-26T04:00:00+00:00\n"),
            ("broken-bad-date", "file", b"2026-02-30T04:00:00Z\n"),
            ("broken-multiline", "file", f"{READ_AT}\n{at_offset(READ_AT, minutes=1)}\n".encode("ascii")),
            ("broken-oversize", "file", b"1" * 100),
            ("symlink-same-value", "symlink-live", f"{READ_AT}\n".encode("ascii")),
            ("symlink-dangling", "symlink-dangling", b""),
            ("fifo", "fifo", b""),
        ):
            with self.subTest(case=label):
                st_dir = self.root / f"st-lt-{label}"
                st_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
                out_p = self.out_dir / f"rec-lt-{label}.json"
                self._write_valid_out(first_made, path=out_p)
                lt = st_dir / "last-trigger"
                target = self.root / f"target-{label}"
                target_stat_before = None
                if kind == "file":
                    lt.write_bytes(payload)
                elif kind == "symlink-live":
                    target.write_bytes(payload)
                    os.chmod(target, 0o644)
                    target_stat_before = target.stat()
                    lt.symlink_to(target)
                elif kind == "symlink-dangling":
                    lt.symlink_to(target)
                elif kind == "fifo":
                    os.mkfifo(lt)
                mark.unlink(missing_ok=True)

                r1 = self.run_cli([
                    "run", "--state", str(st_dir), "--out", str(out_p),
                    "--now", READ_AT, "--timer-rest", "3300",
                ], timeout=5)
                self.assertEqual((r1.returncode, r1.stdout, r1.stderr), (0, "not due\n", ""))
                self.assertFalse(mark.exists())
                self.assertFalse(lt.is_symlink())
                self.assertTrue(stat.S_ISREG(os.lstat(lt).st_mode))
                self.assertEqual(stat.S_IMODE(os.lstat(lt).st_mode), 0o600)
                self.assertEqual(lt.read_bytes(), f"{READ_AT}\n".encode("ascii"))
                if kind == "symlink-live":
                    assert target_stat_before is not None
                    after = target.stat()
                    self.assertEqual((after.st_ino, after.st_mtime_ns, after.st_mode), (target_stat_before.st_ino, target_stat_before.st_mtime_ns, target_stat_before.st_mode))
                    self.assertEqual(target.read_bytes(), payload)
                elif kind == "symlink-dangling":
                    self.assertFalse(target.exists())

                r2 = self.run_cli([
                    "run", "--state", str(st_dir), "--out", str(out_p),
                    "--now", READ_AT, "--timer-rest", "3300",
                ], timeout=5)
                self.assertEqual((r2.returncode, r2.stdout, r2.stderr), (0, "", ""))
                self.assertTrue(mark.exists())
                self.assertEqual(json.loads(out_p.read_text(encoding="utf-8"))["made_at"], READ_AT)

    # spec: specs/ap/observatory.md#R29
    def test_timer_rest_unwritable_last_trigger_runs(self) -> None:
        from unittest import mock

        mark = self._install_mark_ont()
        self._write_valid_out(at_offset(READ_AT, seconds=-60))
        self.set_systemctl_fixture({"result": "success", "last_trigger": self._systemctl_lt(READ_AT)})
        # Subprocess case: directory at last-trigger cannot be replaced (fails even as root).
        dir_st = self.root / "st-lt-dir"
        (dir_st / "last-trigger").mkdir(mode=0o700, parents=True, exist_ok=True)
        r_dir = self.run_cli([
            "run", "--state", str(dir_st), "--out", str(self.out),
            "--now", READ_AT, "--timer-rest", "3300",
        ], timeout=5)
        self.assertEqual((r_dir.returncode, r_dir.stdout, r_dir.stderr), (0, "", ""))
        self.assertTrue(mark.exists())
        self.assertTrue((dir_st / "last-trigger").is_dir())
        self.assertEqual(json.loads(self.out.read_text(encoding="utf-8"))["made_at"], READ_AT)

        # Simulated EACCES writing last-trigger (works even as root).
        mark.unlink(missing_ok=True)
        self._write_valid_out(at_offset(READ_AT, seconds=-60))
        mod = self._mod()
        orig_write = mod.write_atomic

        def fail_trigger_write(path: str, payload: bytes, mode: int = 0o600) -> None:
            if os.path.basename(path) == "last-trigger":
                raise PermissionError(errno.EACCES, "denied", path)
            return orig_write(path, payload, mode)

        out_buf, err_buf = io.StringIO(), io.StringIO()
        with mock.patch.dict(os.environ, self.env, clear=False), mock.patch.object(
            mod, "write_atomic", side_effect=fail_trigger_write
        ), redirect_stdout(out_buf), redirect_stderr(err_buf):
            rc = mod.main([
                "run", "--state", str(self.state), "--out", str(self.out),
                "--now", READ_AT, "--timer-rest", "3300",
            ])
        self.assertEqual((rc, out_buf.getvalue(), err_buf.getvalue()), (0, "", ""))
        self.assertTrue(mark.exists())
        self.assertFalse((self.state / "last-trigger").exists())
        self.assertEqual(json.loads(self.out.read_text(encoding="utf-8"))["made_at"], READ_AT)

    # spec: specs/ap/observatory.md#R29
    def test_without_timer_rest_ignores_trigger_env_and_last_trigger(self) -> None:
        mark = self._install_mark_ont()
        self._write_valid_out(READ_AT)
        self.set_systemctl_fixture({"result": "success", "last_trigger": self._systemctl_lt(READ_AT)})
        timer_env = {
            **self.env,
            "TRIGGER_UNIT": "ap-observatory-record.timer",
            "TRIGGER_TIMER_REALTIME_USEC": "1700000001000000",
        }
        self._clear_systemctl_calls()
        r1 = self.run_cli([
            "run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT,
        ], env=timer_env)
        self.assertEqual((r1.returncode, r1.stdout, r1.stderr), (0, "", ""))
        self.assertTrue(mark.exists())
        self.assertNotIn(self._LT_ARGV[0], self.read_calls("systemctl"))
        lt = self.state / "last-trigger"
        self.assertFalse(lt.exists())

        lt.write_bytes(b"1700000009000000\n")
        mark.unlink(missing_ok=True)
        self._clear_systemctl_calls()
        r2 = self.run_cli([
            "run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT,
        ], env=timer_env)
        self.assertEqual((r2.returncode, r2.stdout, r2.stderr), (0, "", ""))
        self.assertTrue(mark.exists())
        self.assertNotIn(self._LT_ARGV[0], self.read_calls("systemctl"))
        self.assertEqual(lt.read_bytes(), b"1700000009000000\n")

    # spec: specs/ap/observatory.md#R29
    # spec: specs/ap/observatory.md#R3
    def test_timer_rest_decided_under_lock(self) -> None:
        mark = self._install_mark_ont()
        self._write_valid_out(READ_AT)
        self.set_systemctl_fixture({"result": "success", "last_trigger": self._systemctl_lt(READ_AT)})
        self.state.mkdir(mode=0o700, parents=True, exist_ok=True)
        self._clear_systemctl_calls()
        lock_fd = os.open(self.state / "lock", os.O_CREAT | os.O_RDWR, 0o600)
        try:
            fcntl.flock(lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            res = self.run_cli([
                "run", "--state", str(self.state), "--out", str(self.out),
                "--now", READ_AT, "--timer-rest", "3300",
            ])
        finally:
            os.close(lock_fd)
        self.assertEqual((res.returncode, res.stdout, res.stderr), (0, "", ""))
        self.assertFalse(mark.exists())
        self.assertEqual(self.read_calls("systemctl"), [])
        self.assertFalse((self.state / "last-trigger").exists())

    # spec: specs/ap/observatory.md#R29
    # spec: specs/ap/observatory.md#R1
    def test_timer_rest_invalid_values_exit_2(self) -> None:
        mod = self._mod()
        for bad_val in ("0", "-1", "86401", "1.5", "abc", "", "+10", "01", "1_000", " 10 "):
            with self.subTest(value=bad_val):
                with redirect_stderr(io.StringIO()), redirect_stdout(io.StringIO()):
                    with self.assertRaises(SystemExit) as ctx:
                        mod.main(["run", "--state", str(self.state), "--out", str(self.out), "--timer-rest", bad_val])
                self.assertEqual(ctx.exception.code, 2)
        res = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--timer-rest", "0"])
        self.assertEqual(res.returncode, 2)
        for bad_cmd in (
            ["collect", "--state", str(self.state), "--timer-rest", "60"],
            ["project", "--inputs", str(self.root / "in.json"), "--timer-rest", "60"],
            ["check", str(self.out), "--timer-rest", "60"],
        ):
            with self.subTest(cmd=bad_cmd[0]):
                with redirect_stderr(io.StringIO()), redirect_stdout(io.StringIO()):
                    with self.assertRaises(SystemExit) as ctx:
                        mod.main(bad_cmd)
                self.assertEqual(ctx.exception.code, 2)


class TestObservatoryStage1aBackend(ObservatoryTestBase):
    # spec: specs/ap/observatory.md#R5
    # spec: specs/ap/observatory.md#R11
    def test_agy_pane_without_agent_session_gets_stable_key_and_projects_lead(self) -> None:
        self.set_ont_fixture(
            {
                "search": {
                    "intent": [
                        make_search_obj("intent", "w-agy", {"status": "confirmed", "directory": "/root/workspace/work/ws-agy-lead"}),
                    ]
                },
                "log_applied_rows": [
                    make_ont_log_row("row-agy", "2026-12-25T10:00:00Z", "draft_intent", parameters={"intent": "w-agy"}),
                ],
            }
        )
        self.set_herdr_fixture(
            {
                "payload": {
                    "result": {
                        "agents": [
                            {
                                "pane_id": "w93:pP",
                                "terminal_id": "term_663ae8c903b3831",
                                "agent_session": None,
                                "agent_status": "idle",
                                "terminal_title_stripped": "lead-agy-1",
                                "cwd": "/root/workspace/work/ws-agy-lead",
                            },
                            {
                                "pane_id": "w93:pQ",
                                "agent_session": None,
                                "agent_status": "working",
                                "terminal_title_stripped": SENTINEL_SENTENCE,
                                "cwd": "/root/workspace/work/ws-other",
                            },
                            {
                                "terminal_id": "term_only_1",
                                "agent_session": None,
                                "agent_status": "blocked",
                                "terminal_title_stripped": None,
                                "cwd": "/tmp",
                            },
                            {
                                "agent_session": None,
                                "agent_status": "working",
                                "terminal_title_stripped": "lead-no-ids-1",
                                "cwd": "/tmp",
                            },
                            make_herdr_agent("claude-sess-1", "lead-claude-1", state="working", cwd="/root/workspace/work/ws-claude"),
                        ]
                    }
                }
            }
        )
        res1, inp1 = self.collect()
        res2, inp2 = self.collect()
        self.assertEqual(res1.returncode, 0, res1.stderr)
        self.assertEqual(res2.returncode, 0, res2.stderr)
        assert inp1 is not None and inp2 is not None
        self.assertTrue({s["id"]: s["ok"] for s in inp1["sources"]}["panes"])
        self.assertEqual(inp1["panes"], inp2["panes"])
        panes_by_dir = {p["directory"]: p for p in inp1["panes"]}
        self.assertEqual(set(panes_by_dir), {"ws-agy-lead", "ws-other", None, "ws-claude"})
        agy = panes_by_dir["ws-agy-lead"]
        expected_agy = "pane-" + hashlib.sha256(b'["term_663ae8c903b3831","w93:pP","ws-agy-lead"]').hexdigest()[:16]
        self.assertEqual(agy, {"session": expected_agy, "name": "lead-agy-1", "state": "idle", "directory": "ws-agy-lead"})
        self.assertTrue(panes_by_dir["ws-other"]["session"].startswith("pane-"))
        self.assertIsNone(panes_by_dir["ws-other"]["name"])
        self.assertTrue(panes_by_dir[None]["session"].startswith("pane-"))
        self.assertIsNone(panes_by_dir[None]["name"])
        self.assertEqual(panes_by_dir["ws-claude"]["session"], "claude-sess-1")
        self.assertEqual(panes_by_dir["ws-claude"]["name"], "lead-claude-1")
        self.assertNotIn(SENTINEL_SENTENCE, res1.stdout)
        saved_names = json.loads((self.state / "names.json").read_text(encoding="utf-8"))
        self.assertEqual(saved_names[expected_agy], "lead-agy-1")
        self.assertEqual(saved_names["claude-sess-1"], "lead-claude-1")

        rec_res = self.run_cli(["run", "--state", str(self.state), "--out", str(self.out), "--now", READ_AT])
        self.assertEqual(rec_res.returncode, 0, rec_res.stderr)
        rec = json.loads(self.out.read_text(encoding="utf-8"))
        lead_names = {ld["name"]: ld for ld in rec["leads"]}
        self.assertIn("lead-agy-1", lead_names)
        self.assertIn("lead-claude-1", lead_names)
        self.assertEqual(lead_names["lead-agy-1"]["state"], "idle")
        self.assertEqual(lead_names["lead-agy-1"]["works"], [0])

        # Malformed pane identifiers flag panes_ok=False without aborting collect/run,
        # missing agent_session key is skipped cleanly, and NUL bytes cannot collide.
        mod = self._mod()
        ok_c1, k_c1 = mod.synthetic_pane_session({"terminal_id": "a\x00b", "pane_id": "c"}, None)
        ok_c2, k_c2 = mod.synthetic_pane_session({"terminal_id": "a", "pane_id": "b\x00c"}, None)
        self.assertTrue(ok_c1 and ok_c2)
        self.assertNotEqual(k_c1, k_c2)
        for bad_label, bad_agent in (
            ("lone-surrogate", {"agent_session": None, "pane_id": "\ud800", "agent_status": "working", "terminal_title_stripped": "lead-sur-1", "cwd": "/tmp"}),
            ("whitespace-pane", {"agent_session": None, "pane_id": "   ", "agent_status": "working", "terminal_title_stripped": "lead-ws-1", "cwd": "/tmp"}),
            ("non-str-pane", {"agent_session": None, "pane_id": 123, "agent_status": "working", "terminal_title_stripped": "lead-int-1", "cwd": "/tmp"}),
            ("non-str-term", {"agent_session": None, "terminal_id": 456, "pane_id": "w1:p1", "agent_status": "working", "terminal_title_stripped": "lead-int-2", "cwd": "/tmp"}),
        ):
            with self.subTest(bad_pane=bad_label):
                self.set_herdr_fixture({"payload": {"result": {"agents": [bad_agent]}}})
                st_dir = self.root / f"state-bad-{bad_label}"
                out_f = self.root / f"out-bad-{bad_label}.json"
                r_bad, inp_bad = self.collect(state=st_dir)
                self.assertEqual(r_bad.returncode, 0, r_bad.stderr)
                assert inp_bad is not None
                self.assertFalse({s["id"]: s["ok"] for s in inp_bad["sources"]}["panes"])
                self.assertEqual(inp_bad["panes"], [])
                r_run = self.run_cli(["run", "--state", str(st_dir), "--out", str(out_f), "--now", READ_AT])
                self.assertEqual(r_run.returncode, 0, r_run.stderr)

        # Missing agent_session key is skipped cleanly even when pane_id/terminal_id are set.
        self.set_herdr_fixture({"payload": {"result": {"agents": [{"pane_id": "w1:p9", "terminal_id": "term_miss", "agent_status": "working", "terminal_title_stripped": "lead-miss-1", "cwd": "/root/workspace/work/ws-miss"}]}}})
        r_miss, inp_miss = self.collect(state=self.root / "state-miss-key")
        self.assertEqual(r_miss.returncode, 0, r_miss.stderr)
        assert inp_miss is not None
        self.assertTrue({s["id"]: s["ok"] for s in inp_miss["sources"]}["panes"])
        self.assertEqual(inp_miss["panes"], [])

    # spec: specs/ap/observatory.md#R10
    # spec: specs/ap/observatory.md#R28
    def test_open_folded_counts_omitted_open_intents_and_schema_allows_optional(self) -> None:
        # 1) Omitted only by activity window (closed quiet intent must NOT count).
        intents_win = [
            make_intent("w-active", status="confirmed"),
            make_intent("w-quiet-draft", status="draft"),
            make_intent("w-quiet-assumed", status="assumed"),
            make_intent("w-quiet-confirmed", status="confirmed"),
            make_intent("w-old-closed", status="met", closed_at="2026-12-20T00:00:00Z"),
        ]
        log_win = [make_log_row("r1", "2026-12-25T10:00:00Z", "draft_intent", p={"intent": "w-active"})]
        _, rec_win = self.project(make_inputs(intents=intents_win, log=log_win))
        self.assertEqual([w["key"] for w in rec_win["works"]], ["w-active"])
        self.assertEqual(rec_win["open_folded"], 3)

        # 2) Combined: 18 active open intents (2 dropped by MAX_WORKS=16) + 2 quiet open intents + 1 quiet closed.
        intents_cap = [make_intent(f"w-a-{i:02d}", status="confirmed") for i in range(18)] + [
            make_intent("w-q-1", status="draft"),
            make_intent("w-q-2", status="assumed"),
            make_intent("w-closed-cap", status="retired", closed_at="2026-12-20T00:00:00Z"),
        ]
        log_cap = [
            make_log_row(f"rc-{i:02d}", at_offset("2026-12-25T02:00:00Z", minutes=i), "draft_intent", p={"intent": f"w-a-{i:02d}"})
            for i in range(18)
        ]
        _, rec_cap = self.project(make_inputs(intents=intents_cap, log=log_cap))
        self.assertEqual(len(rec_cap["works"]), 16)
        self.assertEqual(rec_cap["open_folded"], 4)

        # 3) Zero when all open intents are visible in works.
        _, rec_zero = self.project(make_inputs(intents=[make_intent("w-only", status="confirmed")], log=[make_log_row("rz", "2026-12-25T10:00:00Z", "draft_intent", p={"intent": "w-only"})]))
        self.assertEqual(rec_zero["open_folded"], 0)

        # 4) Schema: key order, backward compatible without open_folded, rejects invalid values.
        self.assertEqual(_keys_in_schema_order(rec_cap, self.schema_data), [])
        old_rec = make_valid_record()
        self.assertNotIn("open_folded", old_rec)
        for label, doc, exp_rc in (
            ("missing", old_rec, 0),
            ("zero", {**old_rec, "open_folded": 0}, 0),
            ("positive", {**old_rec, "open_folded": 11}, 0),
            ("negative", {**old_rec, "open_folded": -1}, 1),
            ("string", {**old_rec, "open_folded": "11"}, 1),
            ("bool", {**old_rec, "open_folded": True}, 1),
            ("float", {**old_rec, "open_folded": 1.5}, 1),
            ("null", {**old_rec, "open_folded": None}, 1),
        ):
            with self.subTest(open_folded=label):
                fp = self.root / f"of-{label}.json"
                fp.write_text(json.dumps(doc), encoding="utf-8")
                chk = self.run_cli(["check", str(fp)])
                self.assertEqual(chk.returncode, exp_rc, f"{label}: {chk.stderr}")


if __name__ == "__main__":
    unittest.main()
