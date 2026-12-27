#!/usr/bin/env python3
"""Tests for `ap-archive prune <id> --policy <key>` (work@63). Scratch dirs only, stand-ins for ont/rclone/gpg."""
import datetime
import fcntl
import gzip
import hashlib
import importlib.machinery
import importlib.util
import json
import os
import re
import shutil
import sqlite3
import subprocess
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
TOOL = os.path.join(REPO, "scripts", "ap-archive")
NOW_ISO = "2026-12-20T08:00:00Z"
OLD_TS = int(datetime.datetime(2026, 12, 1, 0, 0, tzinfo=datetime.timezone.utc).timestamp())
UUID_A = "11111111-1111-4111-8111-111111111111"
UUID_B = "22222222-2222-4222-8222-222222222222"
UUID_C = "33333333-3333-4333-8333-333333333333"
UUID_D = "44444444-4444-4444-8444-444444444444"
UUID_E = "55555555-5555-4555-8555-555555555555"
RQ_A = "act-rq-" + "a" * 32
RQ_B = "act-rq-" + "b" * 32
POLICY_CLASSES = [
    "session-records", "agy-sessions", "task-dirs", "evals-gt7d",
    "units-closed-gt7d", "deliver-reviews-gt7d", "corpus-releases-old",
]
CLASS_DIRS = {
    "session-records": "vps-session-records-enc",
    "agy-sessions": "vps-agy-sessions-enc",
    "task-dirs": "vps-task-dirs-enc",
    "evals-gt7d": "vps-evals-enc",
    "units-closed-gt7d": "vps-units-enc",
    "deliver-reviews-gt7d": "vps-deliver-reviews-enc",
    "corpus-releases-old": "vps-corpus-enc",
    "archive-cold": "vps-archive-cold-enc",
}

FAKE_RCLONE = r"""#!/usr/bin/env bash
verb=$1; dir() { printf '%s/remote/%s' "$FAKE_DIR" "${1/:/\/}"; }
case "$verb" in
  lsjson)
    if [ -f "$FAKE_DIR/rclone-override.json" ]; then cat "$FAKE_DIR/rclone-override.json"; exit 0; fi
    d=$(dir "${!#}"); [ -d "$d" ] || exit 3
    python3 -I -c '
import hashlib, json, os, sys
d = sys.argv[1]; out = []
for n in sorted(os.listdir(d)):
    data = open(os.path.join(d, n), "rb").read()
    out.append({"Path": n, "Name": n, "Size": len(data), "MimeType": "application/octet-stream",
                "ModTime": "2026-12-20T00:00:00Z", "IsDir": False,
                "Hashes": {"md5": hashlib.md5(data).hexdigest()}, "ID": "id-" + n})
print(json.dumps(out))
' "$d" ;;
  *) exit 9 ;;
esac
"""

FAKE_ONT = r"""#!/usr/bin/env -S python3 -I
import json, os, sys
d = os.environ["FAKE_DIR"]
args = sys.argv[1:]
raw = sys.stdin.read()
body = json.loads(raw) if raw.strip() else {}
with open(os.path.join(d, "ont-calls.log"), "a", encoding="utf-8") as f:
    f.write(json.dumps({"args": args, "body": body, "role_env": os.environ.get("ONT_ROLE")}) + "\n")
st_path = os.path.join(d, "store.json")
st = json.load(open(st_path, encoding="utf-8"))
def save(): json.dump(st, open(st_path, "w", encoding="utf-8"))
def ok_res(result):
    print(json.dumps({"status": "ok", "schema": {"work": {"version": 63}}, "result": result})); sys.exit(0)
def refused(code):
    print(json.dumps({"status": "refused", "code": code, "hint": "h"})); sys.exit(2)
def v(x): return {"kind": "value", "value": x} if x is not None else {"kind": "absent"}
NS = {"instance": "vps://palantirkc", "account": "root"}

if args == ["search"]:
    ot = body.get("object_type")
    if ot in ("intent", "hold"):
        ok_res({"objects": st.get(ot, []), "basis": {"qualified": True}, "continuation": None})
    ok_res({"objects": [], "basis": {"qualified": True}, "continuation": None})

if args == ["get"]:
    oid = body.get("id", {})
    ot, key = oid.get("object_type"), oid.get("native_key")
    if ot == "standing_prune_policy":
        p = st.get("policies", {}).get(key)
        if not p: refused("unavailable")
        if p.get("revoke_after_gets"):
            p["revoke_after_gets"] -= 1
            if p["revoke_after_gets"] == 0:
                p["status"] = "revoked"
            save()
        fields = {k: v(val) for k, val in p.items() if k != "revoke_after_gets"}
        ok_res({"objects": [{"id": {"object_type": "standing_prune_policy", "namespace": NS, "native_key": key},
                             "head": "r1", "observations": [{"revision": "r1", "fields": fields}]}]})
    if ot == "offload_archive":
        a = st.get("archives", {}).get(key)
        if not a: ok_res({"objects": []})
        fields = {k: v(val) for k, val in a.items()}
        ok_res({"objects": [{"id": {"object_type": "offload_archive", "namespace": NS, "native_key": key},
                             "head": "r1", "observations": [{"revision": "r1", "fields": fields}]}]})
    refused("unavailable")

if args[:2] == ["fn", "sql_auto_prune_gate_ok"]:
    ans = st.get("gate_answer", "ok")
    if st.get("gate_refuse"): refused(st["gate_refuse"])
    print(json.dumps({"function": "sql_auto_prune_gate_ok", "domain": "work", "answer": ans, "elapsed_ms": 1}))
    sys.exit(0)

if args[:2] == ["action", "apply"] and len(args) == 4 and args[2] == "--client":
    atype = body.get("action_type")
    if st.get("fail_apply_once") == atype:
        st["fail_apply_once"] = None; save(); refused("unavailable")
    if st.get("fail_apply") == atype:
        refused("submission_criteria")
    applied = st.setdefault("applied", {})
    rk = f'{args[3]}|{body.get("agent")}|{body.get("request_id")}'
    if rk in applied:
        ok_res({"outcome": "already_applied", "action_id": applied[rk], "edits": []})
    params = body.get("parameters", {})
    akey = (params.get("archive") or {}).get("native_key")
    if atype == "auto_prune_offload_archive":
        st.setdefault("archives", {})[akey] = {
            "state": "pruned", "prune_policy_id": params.get("policy_key"),
            "deleted": params.get("deleted"), "bytes_freed": params.get("bytes_freed"),
        }
    elif atype == "close_offload_archive":
        a = st.setdefault("archives", {}).get(akey, {})
        if a.get("prune_policy_id") != params.get("prune_policy_id") or "owner_word" in params:
            refused("submission_criteria")
        a["state"] = "closed"
    else:
        refused("unknown_action")
    applied[rk] = f"act-{len(applied)}"
    save()
    ok_res({"outcome": "applied", "action_id": applied[rk], "edits": []})

refused("invalid_request")
"""


def _load_ap():
    loader = importlib.machinery.SourceFileLoader("ap_archive_policy_mod", TOOL)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def write_file(path, text="hello\n", mtime=OLD_TS):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)
    os.utime(path, (mtime, mtime))
    return path


def _varint(n):
    out = bytearray()
    while n >= 0x80:
        out.append((n & 0x7f) | 0x80)
        n >>= 7
    out.append(n)
    return bytes(out)


def proto_uri_blob(uri, tail=b"\x1a\x00", after=b"z\xeb\x02\xcb\xd0h\xcd\xd1\xbd2", length=None):
    b = uri.encode("utf-8") if isinstance(uri, str) else uri
    ln = len(b) if length is None else length
    inner = b"\n" + _varint(ln) + b
    return (b"\n" + _varint(len(inner) + len(tail)) + inner + tail
            + b"\x12\x0c\x08\xc2\x9b\x83\xd9\x06\x10\x87\xef\xf0\xbc\x01"
            + b"\x1a$c6b28980-449c-486b-99ed-a55fc11613e1"
            + b"2$08053e72-3905-4d13-8578-36c47998019a"
            + b":" + _varint(ln) + b + after)


def make_agy_db(path, blobs, create_wal=False):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    conn = sqlite3.connect(path)
    conn.execute("CREATE TABLE trajectory_metadata_blob (data BLOB)")
    for b in blobs:
        conn.execute("INSERT INTO trajectory_metadata_blob (data) VALUES (?)", (b,))
    conn.commit()
    conn.close()
    os.utime(path, (OLD_TS, OLD_TS))
    if create_wal:
        write_file(path + "-wal", "")
    return path


class PolicyEnv:
    def __init__(self, tmp):
        self.tmp = tmp
        self.bin = os.path.join(tmp, "bin")
        self.state = os.path.join(tmp, "state")
        self.remote = os.path.join(tmp, "remote", "r")
        self.proc = os.path.join(tmp, "proc")
        self.work = os.path.join(tmp, "work")
        self.roots = os.path.join(tmp, "claude")
        self.agy = os.path.join(tmp, "agy")
        self.evals = os.path.join(tmp, "evals")
        self.units = os.path.join(tmp, "units")
        self.corpus = os.path.join(tmp, "corpus")
        self.reviews = os.path.join(tmp, "reviews")
        self.private = os.path.join(tmp, "private")
        for d in (self.bin, self.state, self.remote, self.proc, self.work, self.roots,
                  self.agy, self.evals, self.units, self.corpus, self.reviews, self.private):
            os.makedirs(d, exist_ok=True)
        os.chmod(self.state, 0o700)
        write_file(os.path.join(self.state, "held-paths.json"), json.dumps({"schema_version": 1, "held": []}))
        os.chmod(os.path.join(self.state, "held-paths.json"), 0o600)
        self.rcp = write_file(os.path.join(tmp, "rcp.pub"), "PUB\n")
        self.cfg = write_file(os.path.join(tmp, "cfg.json"),
                              json.dumps({"remote": "r:x", "recipient": self.rcp}))
        self.store_path = os.path.join(tmp, "store.json")
        self.calls_log = os.path.join(tmp, "ont-calls.log")
        self.set_store({"policies": {"pol-1": self.default_policy()}, "archives": {}, "intent": [], "hold": []})
        write_file(self.calls_log, "")
        for name, body in (("rclone", FAKE_RCLONE), ("ont", FAKE_ONT), ("gpg", "#!/usr/bin/env bash\nexit 0\n")):
            p = write_file(os.path.join(self.bin, name), body)
            os.chmod(p, 0o755)
        self.neutral = os.path.join(tmp, "neutral-cwd")
        os.makedirs(self.neutral, exist_ok=True)

    def default_policy(self, **over):
        p = {
            "policy_key": "pol-1",
            "status": "active",
            "mode": "enforce",
            "verification_profile": "v3_host_restore",
            "classes": list(POLICY_CLASSES),
            "expires_at": "2027-01-01T00:00:00Z",
        }
        p.update(over)
        return p

    def set_store(self, data):
        write_file(self.store_path, json.dumps(data))

    def get_store(self):
        return json.load(open(self.store_path, encoding="utf-8"))

    def calls(self):
        with open(self.calls_log, encoding="utf-8") as f:
            return [json.loads(line) for line in f if line.strip()]

    def env(self, extra=None):
        e = {k: v for k, v in os.environ.items() if not k.startswith("AP_ARCHIVE_") and not k.startswith("GIT_")}
        e.update({
            "LC_ALL": "C",
            "PATH": f"{self.bin}:{e.get('PATH', '/usr/bin:/bin')}",
            "FAKE_DIR": self.tmp,
            "AP_BACKUP_CONFIG": self.cfg,
            "AP_ARCHIVE_STATE": self.state,
            "AP_ARCHIVE_PROC": self.proc,
            "AP_ARCHIVE_WORK": self.work,
            "AP_ARCHIVE_ROOTS": self.roots,
            "AP_ARCHIVE_AGY_ACCOUNTS": self.agy,
            "AP_ARCHIVE_EVALS": self.evals,
            "AP_ARCHIVE_UNITS": self.units,
            "AP_ARCHIVE_CORPUS_RELEASES": self.corpus,
            "AP_ARCHIVE_REVIEWS": self.reviews,
            "AP_ARCHIVE_PRIVATE": self.private,
            "AP_ARCHIVE_NOW": NOW_ISO,
        })
        if extra:
            e.update(extra)
        return e

    def make_record(self, cls, paths, links_skipped=0, state="restorable", rid=None, extra=None):
        rows = []
        for p in paths:
            st = os.lstat(p)
            rows.append({
                "path": p.lstrip("/"), "size": st.st_size, "mtime_ns": st.st_mtime_ns,
                "st_ino": st.st_ino, "ctime_ns": st.st_ctime_ns, "sha256": "0" * 64,
            })
        rows.sort(key=lambda r: r["path"])
        manifest = "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows).encode()
        sha = hashlib.sha256(manifest).hexdigest()
        rid = rid or f"{cls}-older-2d-20261226T080000Z-{sha[:8]}"
        rdir = CLASS_DIRS[cls]
        obj_name = f"{rid}.tar.zst.gpg"
        obj_bytes = b"ciphertext-" + rid.encode()
        write_file(os.path.join(self.remote, rdir, obj_name), obj_bytes.decode())
        md5 = hashlib.md5(obj_bytes).hexdigest()
        rec = {
            "id": rid, "class": cls, "cutoff": "2026-12-24T08:00:00Z", "sessions": 1,
            "files": len(rows), "bytes": sum(r["size"] for r in rows), "links_skipped": links_skipped,
            "remote": f"r:{rdir}/{obj_name}", "remote_id": f"id-{obj_name}",
            "md5": md5, "remote_bytes": len(obj_bytes), "sha256": sha,
            "recipient_sha256": "1" * 64, "state": state,
        }
        if cls == "task-dirs":
            rec["work_root"] = self.work
        if extra:
            rec.update(extra)
        with open(os.path.join(self.state, f"{rid}.manifest.gz"), "wb") as f:
            f.write(gzip.compress(manifest, mtime=0))
        with open(os.path.join(self.state, "log.jsonl"), "a", encoding="utf-8") as f:
            f.write(json.dumps(rec, separators=(",", ":")) + "\n")
        return rec

    def last_record(self, rid):
        out = None
        with open(os.path.join(self.state, "log.jsonl"), encoding="utf-8") as f:
            for line in f:
                r = json.loads(line)
                if r.get("id") == rid:
                    out = r
        return out

    def run(self, *args, extra_env=None):
        p = subprocess.run(["python3", "-I", "-B", TOOL] + list(args), env=self.env(extra_env),
                           stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                           text=True, timeout=30)
        data = json.loads(p.stdout) if p.stdout.strip().startswith("{") else p.stdout
        return p.returncode, data, p.stderr.strip()

    def prune(self, rid, policy="pol-1", extra_env=None):
        return self.run("prune", rid, "--policy", policy, "--client", "cli", "--agent", "ag",
                        "--session", "s1", extra_env=extra_env)

    def make_session(self, proj, sid, lines, extra=None):
        pdir = os.path.join(self.roots, "projects", proj)
        j = write_file(os.path.join(pdir, f"{sid}.jsonl"),
                       "".join(json.dumps(ln) + "\n" for ln in lines))
        paths = [j]
        for rel_p, text in (extra or {}).items():
            paths.append(write_file(os.path.join(pdir, sid, rel_p), text))
        return j, paths

    def make_agy(self, acct, sid, blobs, extra=None, create_wal=False):
        base = os.path.join(self.agy, acct, ".gemini", "antigravity-cli")
        db = make_agy_db(os.path.join(base, "conversations", f"{sid}.db"), blobs, create_wal=create_wal)
        shm = write_file(os.path.join(base, "conversations", f"{sid}.db-shm"), "s")
        paths = [db, shm]
        brain = os.path.join(base, "brain", sid)
        for rel_p, text in (extra or {}).items():
            paths.append(write_file(os.path.join(brain, rel_p), text))
        return db, brain, paths


# spec: specs/ap/archive.md#R57
class PolicyPruneTest(unittest.TestCase):
    def setUp(self):
        self._td = tempfile.TemporaryDirectory(prefix="ap-policy-")
        self.e = PolicyEnv(self._td.name)

    def tearDown(self):
        self._td.cleanup()

    def test_usage_requires_exactly_one_of_policy_or_owner_word(self):
        for args in (
            ("prune", "x", "--policy", "p", "--owner-word", "w", "--client", "c", "--agent", "a", "--session", "s"),
            ("prune", "x", "--client", "c", "--agent", "a", "--session", "s"),
        ):
            rc, out, err = self.e.run(*args)
            self.assertEqual(rc, 2)
            self.assertEqual(out, "")
            self.assertEqual(err, '{"error":{"code":"usage"}}')

    def test_policy_and_owner_word_class_allowlists(self):
        f = write_file(os.path.join(self.e.tmp, "work-old", "a.txt"))
        rec = self.e.make_record("archive-cold", [f])
        rc, _, err = self.e.prune(rec["id"])
        self.assertEqual(rc, 2)
        self.assertEqual(err, '{"error":{"code":"upload_only_class"}}')
        self.assertTrue(os.path.exists(f))

        # Owner-word still refuses policy-only classes like deliver-reviews-gt7d.
        rf = write_file(os.path.join(self.e.reviews, f"{RQ_A}.md"))
        rrec = self.e.make_record("deliver-reviews-gt7d", [rf])
        rc, _, err = self.e.run("prune", rrec["id"], "--owner-word", "w", "--client", "c", "--agent", "a", "--session", "s")
        self.assertEqual(rc, 2)
        self.assertEqual(err, '{"error":{"code":"upload_only_class"}}')

    def test_policy_refusals(self):
        _, paths = self.e.make_session("-tmp-p", "s1", [{"cwd": self.e.neutral}])
        rec = self.e.make_record("session-records", paths)
        cases = (
            ({}, "policy_missing"),
            ({"pol-1": self.e.default_policy(status="revoked")}, "policy_not_active"),
            ({"pol-1": self.e.default_policy(mode="dry_run")}, "policy_not_enforced"),
            ({"pol-1": self.e.default_policy(verification_profile="v1_ciphertext_proof")}, "policy_profile_invalid"),
            ({"pol-1": self.e.default_policy(classes=["task-dirs"])}, "policy_class_not_allowed"),
        )
        for pols, want in cases:
            with self.subTest(want=want):
                self.e.set_store({"policies": pols, "archives": {}})
                rc, _, err = self.e.prune(rec["id"])
                self.assertEqual(rc, 2)
                self.assertEqual(err, json.dumps({"error": {"code": want}}, separators=(",", ":")))
                self.assertTrue(os.path.exists(paths[0]))

    def test_gate_called_with_record_bytes_and_refuses(self):
        _, paths = self.e.make_session("-tmp-p", "s1", [{"cwd": self.e.neutral}])
        rec = self.e.make_record("session-records", paths)
        self.e.set_store({"policies": {"pol-1": self.e.default_policy()}, "gate_answer": "active_hold_blocks_prune"})
        rc, _, err = self.e.prune(rec["id"])
        self.assertEqual(rc, 2)
        self.assertEqual(err, '{"error":{"code":"active_hold_blocks_prune"}}')
        self.assertTrue(os.path.exists(paths[0]))
        fn_calls = [c for c in self.e.calls() if c["args"][:2] == ["fn", "sql_auto_prune_gate_ok"]]
        self.assertEqual(len(fn_calls), 1)
        self.assertEqual(fn_calls[0]["body"]["parameters"]["bytes_freed"], rec["bytes"])
        self.assertEqual(fn_calls[0]["role_env"], "prune_runner")

    def test_drive_mismatch_none_two_refuse_before_delete(self):
        _, paths = self.e.make_session("-tmp-p", "s1", [{"cwd": self.e.neutral}])
        rec = self.e.make_record("session-records", paths)
        name = f"{rec['id']}.tar.zst.gpg"
        good = {"Path": name, "Name": name, "Size": rec["remote_bytes"], "IsDir": False,
                "Hashes": {"md5": rec["md5"]}, "ID": rec["remote_id"]}
        ov = os.path.join(self.e.tmp, "rclone-override.json")
        for label, listing in (
            ("wrong_md5", [dict(good, Hashes={"md5": "f" * 32})]),
            ("wrong_size", [dict(good, Size=rec["remote_bytes"] + 1)]),
            ("wrong_id", [dict(good, ID="other-id")]),
            ("none", []),
            ("two", [good, good]),
        ):
            with self.subTest(label=label):
                write_file(ov, json.dumps(listing))
                rc, _, err = self.e.prune(rec["id"])
                self.assertEqual(rc, 2)
                self.assertEqual(err, '{"error":{"code":"readback_mismatch"}}')
                self.assertTrue(os.path.exists(paths[0]))

    def test_stop_between_units_and_resume(self):
        j1, p1 = self.e.make_session("-tmp-p", "s1", [{"cwd": self.e.neutral}])
        j2, p2 = self.e.make_session("-tmp-p", "s2", [{"cwd": self.e.neutral}])
        rec = self.e.make_record("session-records", p1 + p2)
        ap = _load_ap()
        orig_prune_session = ap.prune_session
        stop_file = os.path.join(self.e.state, "STOP")

        def set_stop_after_first(*a, **kw):
            r = orig_prune_session(*a, **kw)
            write_file(stop_file, "stop\n")
            return r

        orig_state = ap.State
        held_states = []

        def make_state():
            s = orig_state()
            held_states.append(s)
            return s

        try:
            with mock.patch.dict(os.environ, self.e.env(), clear=True), \
                 mock.patch.object(ap, "State", side_effect=make_state), \
                 mock.patch.object(ap, "prune_session", side_effect=set_stop_after_first):
                with self.assertRaises(ap.Stop) as ctx:
                    ap.do_prune(rec["id"], {"--policy": "pol-1", "--client": "cli", "--agent": "ag", "--session": "s1"})
        finally:
            for s in held_states:
                s.unlock()
        self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (3, "stopped"))
        self.assertEqual(self.e.last_record(rec["id"])["state"], "restorable")
        self.assertFalse(os.path.exists(j1))
        self.assertTrue(os.path.exists(j2))

        os.unlink(stop_file)
        rc, out, err = self.e.prune(rec["id"])
        self.assertEqual(rc, 0, err)
        self.assertEqual(out["state"], "closed")
        self.assertEqual(out["already_absent"], 1)
        self.assertEqual(out["deleted"], 1)
        self.assertFalse(os.path.exists(j2))

    def test_policy_revoked_between_units_and_resume(self):
        j1, p1 = self.e.make_session("-tmp-p", "s1", [{"cwd": self.e.neutral}])
        j2, p2 = self.e.make_session("-tmp-p", "s2", [{"cwd": self.e.neutral}])
        rec = self.e.make_record("session-records", p1 + p2)
        # Within 5s, policy is read once (initial check) and NOT re-read per unit.
        j3, p3 = self.e.make_session("-tmp-p", "s3", [{"cwd": self.e.neutral}])
        rec_fast = self.e.make_record("session-records", p3,
                                      rid="session-records-older-2d-20261226T080001Z-cccccccc")
        self.e.set_store({"policies": {"pol-1": self.e.default_policy()}, "archives": {}})
        rc, out, err = self.e.prune(rec_fast["id"])
        self.assertEqual(rc, 0, err)
        pol_gets = [c for c in self.e.calls() if c["args"] == ["get"]
                    and (c["body"].get("id") or {}).get("object_type") == "standing_prune_policy"]
        self.assertEqual(len(pol_gets), 1)
        self.assertFalse(os.path.exists(j3))

        # Advancing monotonic clock > 5s before unit 2 re-reads policy and stops cleanly when revoked.
        # get #1: initial check; unit 1 within 5s (no get); unit 2 after +6s -> get #2 (revokes).
        self.e.set_store({"policies": {"pol-1": self.e.default_policy(revoke_after_gets=2)}, "archives": {}})
        ap = _load_ap()
        clock = {"t": 100.0}
        orig_prune_session = ap.prune_session

        def advance_after_first(*a, **kw):
            r = orig_prune_session(*a, **kw)
            clock["t"] += 6.0
            return r

        orig_state = ap.State
        held_states = []

        def make_state():
            s = orig_state()
            held_states.append(s)
            return s

        try:
            with mock.patch.dict(os.environ, self.e.env(), clear=True), \
                 mock.patch.object(ap, "State", side_effect=make_state), \
                 mock.patch.object(ap.time, "monotonic", side_effect=lambda: clock["t"]), \
                 mock.patch.object(ap, "prune_session", side_effect=advance_after_first):
                with self.assertRaises(ap.Stop) as ctx:
                    ap.do_prune(rec["id"], {"--policy": "pol-1", "--client": "cli", "--agent": "ag", "--session": "s1"})
        finally:
            for s in held_states:
                s.unlock()
        self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (3, "stopped"))
        self.assertEqual(self.e.last_record(rec["id"])["state"], "restorable")
        self.assertFalse(os.path.exists(j1))
        self.assertTrue(os.path.exists(j2))

        self.e.set_store({"policies": {"pol-1": self.e.default_policy()}, "archives": {}})
        rc, out, err = self.e.prune(rec["id"])
        self.assertEqual(rc, 0, err)
        self.assertEqual(out["state"], "closed")
        self.assertEqual(out["already_absent"], 1)
        self.assertEqual(out["deleted"], 1)
        self.assertFalse(os.path.exists(j2))

    def test_repo_protected_cached_per_run(self):
        shared_cwd = os.path.join(self.e.tmp, "shared-repo-cwd")
        os.makedirs(shared_cwd)
        _, p1 = self.e.make_session("-tmp-p", "sc1", [{"cwd": shared_cwd}])
        _, p2 = self.e.make_session("-tmp-p", "sc2", [{"cwd": shared_cwd}])
        rec = self.e.make_record("session-records", p1 + p2)
        ap = _load_ap()
        calls = {"n": 0}
        orig = ap._repo_protected_uncached

        def count_uncached(path):
            calls["n"] += 1
            return orig(path)

        orig_state = ap.State
        held_states = []

        def make_state():
            s = orig_state()
            held_states.append(s)
            return s

        try:
            with mock.patch.dict(os.environ, self.e.env(), clear=True), \
                 mock.patch.object(ap, "State", side_effect=make_state), \
                 mock.patch.object(ap, "_repo_protected_uncached", side_effect=count_uncached):
                out = ap.do_judge(rec["id"])
        finally:
            for s in held_states:
                s.unlock()
        self.assertEqual(out["units"], 2)
        self.assertEqual(calls["n"], 1)

    def test_cut_before_store_finished_by_next_run(self):
        j1, p1 = self.e.make_session("-tmp-p", "s1", [{"cwd": self.e.neutral}])
        rec = self.e.make_record("session-records", p1)
        self.e.set_store({"policies": {"pol-1": self.e.default_policy()}, "fail_apply_once": "auto_prune_offload_archive"})
        rc, out, err = self.e.prune(rec["id"])
        self.assertEqual(rc, 3)
        self.assertEqual(err, '{"error":{"code":"policy_apply_refused"}}')
        self.assertEqual(self.e.last_record(rec["id"])["state"], "pruned")
        self.assertFalse(os.path.exists(j1))

        rc, out, err = self.e.prune(rec["id"])
        self.assertEqual(rc, 0, err)
        self.assertEqual(out["state"], "closed")
        applies = [c["body"] for c in self.e.calls() if c["args"][:2] == ["action", "apply"]]
        actions = [b["action_type"] for b in applies]
        self.assertIn("auto_prune_offload_archive", actions)
        self.assertIn("close_offload_archive", actions)
        close_b = [b for b in applies if b["action_type"] == "close_offload_archive"][0]
        self.assertEqual(close_b["parameters"]["prune_policy_id"], "pol-1")
        self.assertNotIn("owner_word", close_b["parameters"])

    def test_extra_file_and_extra_link_keep_unit_but_counted_link_deleted(self):
        f1 = write_file(os.path.join(self.e.units, "u-extra", "a.txt"))
        f2 = write_file(os.path.join(self.e.units, "u-link-bad", "a.txt"))
        f3 = write_file(os.path.join(self.e.units, "u-link-ok", "a.txt"))
        os.symlink("/etc/hostname", os.path.join(self.e.units, "u-link-ok", "ok-link"))
        rec = self.e.make_record("units-closed-gt7d", [f1, f2, f3], links_skipped=1)
        write_file(os.path.join(self.e.units, "u-extra", "added.txt"), "new")
        # links_skipped=1 is consumed by u-link-ok; wait: alphabetically u-link-bad runs before u-link-ok,
        # so add a second symlink in u-link-bad (2 > budget 1) to guarantee kept_changed on u-link-bad.
        os.symlink("/etc/hostname", os.path.join(self.e.units, "u-link-bad", "bad-link-1"))
        os.symlink("/etc/hostname", os.path.join(self.e.units, "u-link-bad", "bad-link-2"))

        rc, out, err = self.e.prune(rec["id"])
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(f1))
        self.assertTrue(os.path.exists(f2))
        self.assertFalse(os.path.exists(f3))
        self.assertFalse(os.path.lexists(os.path.join(self.e.units, "u-link-ok")))
        self.assertEqual(out["kept_changed"], 2)
        self.assertEqual(out["deleted"], 1)

    def test_agy_sessions_uri_wal_and_proc_rules(self):
        edu_dir = os.path.join(self.e.tmp, "edu-proj")
        os.makedirs(edu_dir)
        spaced = os.path.join(self.e.tmp, "plain dir")
        os.makedirs(spaced)
        db_ok, br_ok, p_ok = self.e.make_agy("acct", UUID_A,
                                             [proto_uri_blob(f"file://{spaced.replace(' ', '%20')}")],
                                             extra={"notes.txt": "ok"})
        db_edu, _, p_edu = self.e.make_agy("acct", UUID_B, [proto_uri_blob(f"file://{edu_dir}")], extra={"n.txt": "x"})
        db_none, _, p_none = self.e.make_agy("acct", UUID_C, [b"no uri here"], extra={"n.txt": "x"})
        db_wal, _, p_wal = self.e.make_agy("acct", UUID_D, [proto_uri_blob(f"file://{self.e.neutral}")],
                                           extra={"n.txt": "x"}, create_wal=True)
        db_badpct, _, p_badpct = self.e.make_agy("acct", UUID_E, [proto_uri_blob(b"file:///tmp/bad%ZZpath")],
                                                 extra={"n.txt": "x"})
        rec = self.e.make_record("agy-sessions", p_ok + p_edu + p_none + p_wal + p_badpct)

        rc, out, err = self.e.prune(rec["id"])
        self.assertEqual(rc, 0, err)
        self.assertFalse(os.path.exists(db_ok))
        self.assertFalse(os.path.exists(br_ok))
        self.assertTrue(os.path.isdir(os.path.dirname(db_ok)))
        for kept_db in (db_edu, db_none, db_wal, db_badpct):
            self.assertTrue(os.path.exists(kept_db), f"wrongly deleted {kept_db}")
        self.assertEqual(out["deleted"], len(p_ok))

    def test_agy_proto_varint_cases(self):
        real_blob = (
            b"\n2\n.file:///root/workspace/work/ws-credit-pool-use\x1a\x00"
            b"\x12\x0c\x08\xc2\x9b\x83\xd9\x06\x10\x87\xef\xf0\xbc\x01"
            b"\x1a$c6b28980-449c-486b-99ed-a55fc11613e1"
            b"2$08053e72-3905-4d13-8578-36c47998019a"
            b":.file:///root/workspace/work/ws-credit-pool-usez\xeb\x02\xcb\xd0h\xcd\xd1\xbd2"
        )
        self.assertEqual(proto_uri_blob("file:///root/workspace/work/ws-credit-pool-use"), real_blob)
        ws_neutral = os.path.join(self.e.tmp, "ws-credit-pool-use")
        os.makedirs(ws_neutral)
        ws_edu = os.path.join(self.e.tmp, "ws-edu-pool-use")
        os.makedirs(ws_edu)
        real_neutral_blob = proto_uri_blob(f"file://{ws_neutral}")
        real_edu_blob = proto_uri_blob(f"file://{ws_edu}")
        long_dir = os.path.join(self.e.tmp, "d" * 128)
        os.makedirs(long_dir)
        long_uri = f"file://{long_dir}".encode("utf-8")
        self.assertGreaterEqual(len(long_uri), 128)
        ed_dir = os.path.join(self.e.tmp, "ed")
        os.makedirs(ed_dir)
        edu_dir = os.path.join(self.e.tmp, "edu")
        os.makedirs(edu_dir)
        neutral_uri = f"file://{self.e.neutral}".encode("utf-8")

        cases = (
            ("real_neutral", real_neutral_blob, True),
            ("real_protected", real_edu_blob, False),
            ("len_ge_128", proto_uri_blob(long_uri), True),
            ("len_too_short", proto_uri_blob(neutral_uri, length=6), False),
            ("len_past_end", b"\n" + _varint(len(neutral_uri) + 1) + neutral_uri, False),
            ("len_swallows_ctrl", b"\n" + _varint(len(neutral_uri) + 1) + neutral_uri + b"\x1a", False),
            ("len_with_space", proto_uri_blob(f"file://{self.e.tmp}/a b"), False),
            ("len_with_quote", proto_uri_blob(f'file://{self.e.tmp}/a"b'), False),
            ("len_3byte_varint", b"\x80\x80\x01" + neutral_uri, False),
            ("str_value", f"file://{self.e.neutral}", False),
            ("next_letter_neutral", proto_uri_blob(f"file://{ed_dir}", tail=b"u\x00", after=b"u\x00"), True),
            ("next_letter_protected", proto_uri_blob(f"file://{edu_dir}", tail=b"z\x00", after=b"z\x00"), False),
        )
        all_paths, want = [], []
        for idx, (label, blob, should_go) in enumerate(cases, start=1):
            sid = f"{idx:08d}-1111-4111-8111-111111111111"
            db, _, paths = self.e.make_agy("acct", sid, [blob], extra={"n.txt": "x"})
            all_paths.extend(paths)
            want.append((label, db, should_go))
        rec = self.e.make_record("agy-sessions", all_paths)

        rc, _, err = self.e.prune(rec["id"])
        self.assertEqual(rc, 0, err)
        for label, db, should_go in want:
            with self.subTest(case=label):
                self.assertEqual(not os.path.exists(db), should_go, f"{label}: {db}")

    def test_agy_deleted_db_last(self):
        db_ok, _, p_ok = self.e.make_agy("acct", UUID_A, [proto_uri_blob(f"file://{self.e.neutral}")],
                                         extra={"a.txt": "1", "b.txt": "2"})
        rec = self.e.make_record("agy-sessions", p_ok)
        ap = _load_ap()
        order = []
        orig_unlink = os.unlink

        def track_unlink(name, dir_fd=None):
            order.append(name)
            return orig_unlink(name, dir_fd=dir_fd)

        with mock.patch.dict(os.environ, self.e.env(), clear=True), \
             mock.patch.object(ap.os, "unlink", side_effect=track_unlink):
            out = ap.do_prune(rec["id"], {"--policy": "pol-1", "--client": "cli", "--agent": "ag", "--session": "s1"})
        self.assertEqual(out["state"], "closed")
        self.assertEqual(order[-1], f"{UUID_A}.db")

    def test_session_kept_when_project_dir_matches_living_cwd_or_id_in_proc(self):
        active_cwd = os.path.join(self.e.tmp, "live_proj")
        os.makedirs(active_cwd)
        slug = re.sub(r"[^A-Za-z0-9]", "-", active_cwd)
        j_cwd, p_cwd = self.e.make_session(slug, "s-cwd", [{"cwd": self.e.neutral}])
        j_cmd, p_cmd = self.e.make_session("-tmp-other", "sess-live-cmd", [{"cwd": self.e.neutral}])
        j_env, p_env = self.e.make_session("-tmp-other", "sess-live-env", [{"cwd": self.e.neutral}])
        j_ok, p_ok = self.e.make_session("-tmp-other", "sess-free", [{"cwd": self.e.neutral}])
        os.makedirs(os.path.join(self.e.proc, "123"))
        os.symlink(active_cwd, os.path.join(self.e.proc, "123", "cwd"))
        write_file(os.path.join(self.e.proc, "123", "cmdline"), "claude\0--resume\0sess-live-cmd\0")
        write_file(os.path.join(self.e.proc, "123", "environ"), "FOO=1\0SESSION=sess-live-env\0")
        rec = self.e.make_record("session-records", p_cwd + p_cmd + p_env + p_ok)

        rc, out, err = self.e.prune(rec["id"])
        self.assertEqual(rc, 0, err)
        for p in (j_cwd, j_cmd, j_env):
            self.assertTrue(os.path.exists(p), f"wrongly deleted {p}")
        self.assertFalse(os.path.exists(j_ok))

    def test_missing_cwd_judged_by_name_and_nearest_parent_realpath(self):
        edu_real = os.path.join(self.e.tmp, "edu-real")
        os.makedirs(edu_real)
        link = os.path.join(self.e.tmp, "neutral-link")
        os.symlink(edu_real, link)
        j_ok, p_ok = self.e.make_session("-tmp-p", "s-ok", [{"cwd": os.path.join(self.e.tmp, "gone-neutral", "wt")}])
        j_edu, p_edu = self.e.make_session("-tmp-p", "s-edu", [{"cwd": os.path.join(self.e.tmp, "edu-gone", "wt")}])
        j_par, p_par = self.e.make_session("-tmp-p", "s-par", [{"cwd": os.path.join(link, "gone-wt")}])
        rec = self.e.make_record("session-records", p_ok + p_edu + p_par)

        rc, out, err = self.e.prune(rec["id"])
        self.assertEqual(rc, 0, err)
        self.assertFalse(os.path.exists(j_ok))
        self.assertTrue(os.path.exists(j_edu))
        self.assertTrue(os.path.exists(j_par))

    def test_deliver_reviews_groups_by_prefix_and_keeps_kept_dir(self):
        r1a = write_file(os.path.join(self.e.reviews, f"{RQ_A}.md"), "a")
        r1b = write_file(os.path.join(self.e.reviews, f"{RQ_A}-meta.json"), "b")
        r2 = write_file(os.path.join(self.e.reviews, f"{RQ_B}.md"), "c")
        rkept = write_file(os.path.join(self.e.reviews, "kept", f"{RQ_A}.md"), "keep")
        rother = write_file(os.path.join(self.e.reviews, "readme.txt"), "keep")
        rec = self.e.make_record("deliver-reviews-gt7d", [r1a, r1b, r2, rkept, rother])

        rc, out, err = self.e.prune(rec["id"])
        self.assertEqual(rc, 0, err)
        for gone in (r1a, r1b, r2):
            self.assertFalse(os.path.exists(gone))
        for kept in (rkept, rother):
            self.assertTrue(os.path.exists(kept))
        self.assertEqual(out["deleted"], 3)
        self.assertEqual(out["kept_protected"], 2)

    def test_corpus_releases_current_previous_and_lock(self):
        cur = write_file(os.path.join(self.e.corpus, "rel-cur", "data.db"), "1")
        prev = write_file(os.path.join(self.e.corpus, "rel-prev", "data.db"), "2")
        old = write_file(os.path.join(self.e.corpus, "rel-old", "data.db"), "3")
        write_file(os.path.join(self.e.corpus, "current.json"),
                   json.dumps({"release_id": "rel-cur", "previous": "rel-prev"}))
        lock_p = write_file(os.path.join(self.e.corpus, ".build.lock"), "")
        rec = self.e.make_record("corpus-releases-old", [cur, prev, old])

        # While exclusively locked, everything stays kept_protected.
        with open(lock_p, "r+") as lf:
            fcntl.flock(lf.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            rc, out, err = self.e.prune(rec["id"])
            fcntl.flock(lf.fileno(), fcntl.LOCK_UN)
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(old))
        self.assertEqual(out["kept_protected"], 3)

        # After unlock, a restorable record deletes only rel-old.
        rec2 = self.e.make_record("corpus-releases-old", [cur, prev, old],
                                  rid="corpus-releases-old-older-1d-20261226T080100Z-bbbbbbbb")
        rc, out, err = self.e.prune(rec2["id"])
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(cur))
        self.assertTrue(os.path.exists(prev))
        self.assertFalse(os.path.exists(old))
        self.assertEqual(out["deleted"], 1)

    def test_evals_and_task_dirs_and_open_inodes_once_per_unit(self):
        ef = [write_file(os.path.join(self.e.evals, "suite", "run1", f"f{i}.txt"), f"{i}") for i in range(6)]
        eg = write_file(os.path.join(self.e.evals, "suite", "gate-mol-1", "g.txt"), "g")
        rec = self.e.make_record("evals-gt7d", ef + [eg])
        ap = _load_ap()
        calls = {"n": 0}
        orig_open_inodes = ap.open_inodes

        def count_open_inodes():
            calls["n"] += 1
            return orig_open_inodes()

        orig_state = ap.State
        held_states = []

        def make_state():
            s = orig_state()
            held_states.append(s)
            return s

        try:
            with mock.patch.dict(os.environ, self.e.env(), clear=True), \
                 mock.patch.object(ap, "State", side_effect=make_state), \
                 mock.patch.object(ap, "open_inodes", side_effect=count_open_inodes):
                out = ap.do_prune(rec["id"], {"--policy": "pol-1", "--client": "cli", "--agent": "ag", "--session": "s1"})
        finally:
            for s in held_states:
                s.unlock()
        self.assertEqual(out["state"], "closed")
        self.assertEqual(out["deleted"], 6)
        self.assertEqual(out["kept_protected"], 1)
        self.assertEqual(calls["n"], 1)
        self.assertTrue(os.path.exists(eg))

        tf = write_file(os.path.join(self.e.work, "ws-done", "a.txt"), "ok")
        trec = self.e.make_record("task-dirs", [tf])
        rc, out, err = self.e.prune(trec["id"])
        self.assertEqual(rc, 0, err)
        self.assertEqual(out["deleted"], 1)
        self.assertFalse(os.path.exists(tf))

    def test_policy_expiry_before_delete(self):
        _, paths = self.e.make_session("-tmp-p", "s-exp", [{"cwd": self.e.neutral}])
        rec = self.e.make_record("session-records", paths)
        p_missing = self.e.default_policy()
        del p_missing["expires_at"]
        cases = (
            ("already_expired_past", self.e.default_policy(expires_at="2026-12-20T07:59:59Z"), "policy_expired"),
            ("already_expired_eq", self.e.default_policy(expires_at=NOW_ISO), "policy_expired"),
            ("missing", p_missing, "policy_expiry_missing"),
            ("text", self.e.default_policy(expires_at="not-a-timestamp"), "policy_expiry_invalid"),
            ("int", self.e.default_policy(expires_at=1797753600), "policy_expiry_invalid"),
        )
        for label, pol, want in cases:
            with self.subTest(case=label):
                self.e.set_store({"policies": {"pol-1": pol}, "archives": {}})
                rc, _, err = self.e.prune(rec["id"])
                self.assertEqual(rc, 2)
                self.assertEqual(err, json.dumps({"error": {"code": want}}, separators=(",", ":")))
                self.assertTrue(os.path.exists(paths[0]))

    def test_policy_expires_after_first_of_three_then_closes_under_new_policy(self):
        j1, p1 = self.e.make_session("-tmp-p", "s1", [{"cwd": self.e.neutral}], extra={"a.txt": "11111"})
        j2, p2 = self.e.make_session("-tmp-p", "s2", [{"cwd": self.e.neutral}], extra={"b.txt": "2222222"})
        j3, p3 = self.e.make_session("-tmp-p", "s3", [{"cwd": self.e.neutral}], extra={"c.txt": "333333333"})
        rec = self.e.make_record("session-records", p1 + p2 + p3)
        b1 = sum(os.lstat(p).st_size for p in p1)
        b_all = sum(os.lstat(p).st_size for p in p1 + p2 + p3)
        # Valid at start (NOW_ISO = 08:00:00Z), expires at 08:00:03Z; monotonic advances 6s after unit 1.
        pol1 = self.e.default_policy(policy_key="pol-1", expires_at="2026-12-20T08:00:03Z")
        pol2 = self.e.default_policy(policy_key="pol-2", expires_at="2027-01-01T00:00:00Z")
        self.e.set_store({"policies": {"pol-1": pol1, "pol-2": pol2}, "archives": {}})
        ap = _load_ap()
        clock = {"t": 100.0}
        orig_prune_session = ap.prune_session

        def advance_after_first(*a, **kw):
            r = orig_prune_session(*a, **kw)
            clock["t"] += 6.0
            return r

        orig_state = ap.State
        held_states = []

        def make_state():
            s = orig_state()
            held_states.append(s)
            return s

        try:
            with mock.patch.dict(os.environ, self.e.env(), clear=True), \
                 mock.patch.object(ap, "State", side_effect=make_state), \
                 mock.patch.object(ap.time, "monotonic", side_effect=lambda: clock["t"]), \
                 mock.patch.object(ap, "prune_session", side_effect=advance_after_first):
                with self.assertRaises(ap.Stop) as ctx:
                    ap.do_prune(rec["id"], {"--policy": "pol-1", "--client": "cli", "--agent": "ag", "--session": "s1"})
        finally:
            for s in held_states:
                s.unlock()
        self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (3, "policy_expired"))
        self.assertFalse(os.path.exists(j1))
        self.assertTrue(os.path.exists(j2))
        self.assertTrue(os.path.exists(j3))
        last = self.e.last_record(rec["id"])
        self.assertEqual(last["state"], "restorable")
        self.assertEqual(last["deleted"], len(p1))
        self.assertEqual(last["bytes_freed"], b1)
        self.assertEqual(ctx.exception.line["deleted"], len(p1))
        self.assertEqual(ctx.exception.line["bytes_freed"], b1)

        # Resume under a new valid policy pol-2: rest goes, closed, bytes_freed is the sum, none twice.
        rc, out, err = self.e.prune(rec["id"], policy="pol-2")
        self.assertEqual(rc, 0, err)
        self.assertEqual(out["state"], "closed")
        self.assertEqual(out["prune_policy_id"], "pol-2")
        self.assertFalse(os.path.exists(j2))
        self.assertFalse(os.path.exists(j3))
        self.assertEqual(out["already_absent"], len(p1))
        self.assertEqual(out["deleted"], len(p2) + len(p3))
        self.assertEqual(out["bytes_freed"], b_all)
        store_arch = self.e.get_store()["archives"][rec["id"]]
        self.assertEqual(store_arch["state"], "closed")
        self.assertEqual(store_arch["prune_policy_id"], "pol-2")
        self.assertEqual(store_arch["bytes_freed"], b_all)

    def _rewrite_in_place_same_meta(self, path):
        import time as _t
        st0 = os.lstat(path)
        with open(path, "rb") as f:
            old = f.read()
        new = bytes((b ^ 0x01) for b in old)
        self.assertEqual(len(new), len(old))
        _t.sleep(0.01)
        with open(path, "r+b") as f:
            f.seek(0)
            f.write(new)
            f.flush()
        os.utime(path, ns=(st0.st_atime_ns, st0.st_mtime_ns))
        st1 = os.lstat(path)
        self.assertEqual(st1.st_ino, st0.st_ino)
        self.assertEqual(st1.st_size, st0.st_size)
        self.assertEqual(st1.st_mtime_ns, st0.st_mtime_ns)
        self.assertNotEqual(st1.st_ctime_ns, st0.st_ctime_ns)

    def test_ctime_rewrite_between_upload_and_prune_keeps_unit_all_classes(self):
        # Test across policy classes where rewriting a regular file in place is possible.
        units = []
        _, sr_p = self.e.make_session("-tmp-p", "s-ct", [{"cwd": self.e.neutral}], extra={"a.txt": "hello\n"})
        units.append(("session-records", sr_p, sr_p[1]))
        _, _, ag_p = self.e.make_agy("acct", UUID_A, [proto_uri_blob(f"file://{self.e.neutral}")], extra={"a.txt": "hello\n"})
        units.append(("agy-sessions", ag_p, ag_p[-1]))
        td_f = write_file(os.path.join(self.e.work, "ws-ct", "a.txt"), "hello\n")
        units.append(("task-dirs", [td_f], td_f))
        ev_f = write_file(os.path.join(self.e.evals, "suite", "run-ct", "a.txt"), "hello\n")
        units.append(("evals-gt7d", [ev_f], ev_f))
        un_f = write_file(os.path.join(self.e.units, "u-ct", "a.txt"), "hello\n")
        units.append(("units-closed-gt7d", [un_f], un_f))
        rv_f = write_file(os.path.join(self.e.reviews, f"{RQ_A}.md"), "hello\n")
        units.append(("deliver-reviews-gt7d", [rv_f], rv_f))
        write_file(os.path.join(self.e.corpus, "current.json"),
                   json.dumps({"release_id": "rel-cur", "previous": "rel-prev"}))
        cp_f = write_file(os.path.join(self.e.corpus, "rel-ct", "data.db"), "hello\n")
        units.append(("corpus-releases-old", [cp_f], cp_f))

        for cls, paths, target in units:
            with self.subTest(cls=cls):
                rec = self.e.make_record(cls, paths)
                self._rewrite_in_place_same_meta(target)
                rc_j, out_j, err_j = self.e.run("judge", rec["id"])
                self.assertEqual(rc_j, 0, err_j)
                with open(out_j["path"], encoding="utf-8") as jf:
                    jrows = [json.loads(ln) for ln in jf if ln.strip()]
                self.assertEqual(jrows[0]["decision"], "kept_changed")
                self.assertEqual(jrows[0]["reason"], "changed")
                rc_p, out_p, err_p = self.e.prune(rec["id"])
                self.assertEqual(rc_p, 0, err_p)
                self.assertEqual(out_p["deleted"], 0)
                self.assertEqual(out_p["kept_changed"], 1)
                for p in paths:
                    self.assertTrue(os.path.exists(p), p)

    def test_ctime_rewrite_after_judgement_before_unlink_keeps_file(self):
        td_f = write_file(os.path.join(self.e.work, "ws-ct-race", "a.txt"), "hello\n")
        rec = self.e.make_record("task-dirs", [td_f])
        ap = _load_ap()
        orig_probe = ap.probe
        fired = {"done": False}

        def hook_probe(row, held, delete=False, require_single_link=False,
                       require_identity=False, expected_ctimes=None):
            if delete and not fired["done"]:
                fired["done"] = True
                self._rewrite_in_place_same_meta(td_f)
            return orig_probe(row, held, delete=delete, require_single_link=require_single_link,
                              require_identity=require_identity, expected_ctimes=expected_ctimes)

        orig_state = ap.State
        held_states = []

        def make_state():
            s = orig_state()
            held_states.append(s)
            return s

        try:
            with mock.patch.dict(os.environ, self.e.env(), clear=True), \
                 mock.patch.object(ap, "State", side_effect=make_state), \
                 mock.patch.object(ap, "probe", side_effect=hook_probe):
                out = ap.do_prune(rec["id"], {"--policy": "pol-1", "--client": "cli", "--agent": "ag", "--session": "s1"})
        finally:
            for s in held_states:
                s.unlock()
        self.assertTrue(fired["done"])
        self.assertEqual(out["deleted"], 0)
        self.assertEqual(out["kept_changed"], 1)
        self.assertTrue(os.path.exists(td_f))

    def test_hardlink_self_unlink_ctime_not_falsely_kept_but_later_rewrite_is(self):
        # Two hard-linked files in one unit (units-closed-gt7d allows internal hardlinks).
        a = write_file(os.path.join(self.e.units, "u-hl-ok", "a.txt"), "shared\n")
        b = os.path.join(self.e.units, "u-hl-ok", "b.txt")
        os.link(a, b)
        rec_ok = self.e.make_record("units-closed-gt7d", [a, b])
        rc_j, out_j, err_j = self.e.run("judge", rec_ok["id"])
        self.assertEqual(rc_j, 0, err_j)
        self.assertEqual(out_j["decisions"]["go"]["files"], 2)
        rc_p, out_p, err_p = self.e.prune(rec_ok["id"])
        self.assertEqual(rc_p, 0, err_p)
        self.assertEqual(out_p["deleted"], 2)
        self.assertFalse(os.path.exists(a))
        self.assertFalse(os.path.exists(b))

        # If b is rewritten in place between unlink(a) and probe(b), b MUST stay.
        c = write_file(os.path.join(self.e.units, "u-hl-rw", "a.txt"), "shared\n")
        d = os.path.join(self.e.units, "u-hl-rw", "b.txt")
        os.link(c, d)
        rec_rw = self.e.make_record("units-closed-gt7d", [c, d],
                                    rid="units-closed-gt7d-older-7d-20261226T080100Z-dddddddd")
        ap = _load_ap()
        orig_probe = ap.probe
        fired = {"done": False}

        def hook_probe(row, held, delete=False, require_single_link=False,
                       require_identity=False, expected_ctimes=None):
            res = orig_probe(row, held, delete=delete, require_single_link=require_single_link,
                             require_identity=require_identity, expected_ctimes=expected_ctimes)
            if delete and res == "deleted" and not fired["done"]:
                fired["done"] = True
                self._rewrite_in_place_same_meta(d)
            return res

        orig_state = ap.State
        held_states = []

        def make_state():
            s = orig_state()
            held_states.append(s)
            return s

        try:
            with mock.patch.dict(os.environ, self.e.env(), clear=True), \
                 mock.patch.object(ap, "State", side_effect=make_state), \
                 mock.patch.object(ap, "probe", side_effect=hook_probe):
                out = ap.do_prune(rec_rw["id"], {"--policy": "pol-1", "--client": "cli", "--agent": "ag", "--session": "s1"})
        finally:
            for s in held_states:
                s.unlock()
        self.assertTrue(fired["done"])
        self.assertEqual(out["deleted"], 1)
        self.assertEqual(out["kept_changed"], 1)
        self.assertFalse(os.path.exists(c))
        self.assertTrue(os.path.exists(d))

    def test_missing_ino_or_ctime_keeps_under_policy_only(self):
        for field, want_reason in (("st_ino", "missing_ino"), ("ctime_ns", "missing_ctime")):
            with self.subTest(missing=field):
                j, paths = self.e.make_session("-tmp-p", f"s-miss-{field}", [{"cwd": self.e.neutral}])
                rec = self.e.make_record("session-records", paths)
                mp = os.path.join(self.e.state, f"{rec['id']}.manifest.gz")
                with open(mp, "rb") as mf:
                    rows = [json.loads(ln) for ln in gzip.decompress(mf.read()).splitlines()]
                for r in rows:
                    del r[field]
                manifest = "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows).encode()
                sha = hashlib.sha256(manifest).hexdigest()
                with open(mp, "wb") as f:
                    f.write(gzip.compress(manifest, mtime=0))
                rec_m = dict(rec, sha256=sha)
                with open(os.path.join(self.e.state, "log.jsonl"), "a", encoding="utf-8") as f:
                    f.write(json.dumps(rec_m, separators=(",", ":")) + "\n")

                rc_j, out_j, err_j = self.e.run("judge", rec["id"])
                self.assertEqual(rc_j, 0, err_j)
                with open(out_j["path"], encoding="utf-8") as jf:
                    jrows = [json.loads(ln) for ln in jf if ln.strip()]
                self.assertEqual(jrows[0]["decision"], "kept_changed")
                self.assertEqual(jrows[0]["reason"], want_reason)

                rc_p, out_p, err_p = self.e.prune(rec["id"])
                self.assertEqual(rc_p, 0, err_p)
                self.assertEqual(out_p["deleted"], 0)
                self.assertEqual(out_p["kept_changed"], len(paths))
                self.assertTrue(os.path.exists(j))

                # Under --owner-word nothing changes: file is still deleted.
                ap = _load_ap()
                with mock.patch.dict(os.environ, self.e.env(), clear=True):
                    counts = {"deleted": 0, "kept_changed": 0, "kept_open": 0, "kept_with_session": 0,
                              "kept_protected": 0, "already_absent": 0, "bytes_freed": 0}
                    ap.prune_session(ap.rel(j[:-len(".jsonl")]), rows, counts)
                self.assertEqual(counts["deleted"], len(paths))
                self.assertFalse(os.path.exists(j))

    def test_agy_brain_transcript_full_jsonl_go_and_added_jsonl_stays(self):
        # Unchanged brain/<sid>/.system_generated/logs/transcript_full.jsonl -> judge go, prune deletes whole.
        db_ok, br_ok, p_ok = self.e.make_agy(
            "acct", UUID_A, [proto_uri_blob(f"file://{self.e.neutral}")],
            extra={".system_generated/logs/transcript_full.jsonl": '{"step":1}\n'},
        )
        # Same, with a second .jsonl added after upload -> judge kept_changed (extra_file), prune keeps whole.
        db_add, br_add, p_add = self.e.make_agy(
            "acct", UUID_B, [proto_uri_blob(f"file://{self.e.neutral}")],
            extra={".system_generated/logs/transcript_full.jsonl": '{"step":1}\n'},
        )
        rec = self.e.make_record("agy-sessions", p_ok + p_add)
        extra_j = write_file(os.path.join(br_add, ".system_generated/logs/transcript_extra.jsonl"), '{"step":2}\n')

        rc_j, out_j, err_j = self.e.run("judge", rec["id"])
        self.assertEqual(rc_j, 0, err_j)
        jrows = [json.loads(ln) for ln in open(out_j["path"], encoding="utf-8") if ln.strip()]
        by_sid = {os.path.basename(r["key"]): r for r in jrows}
        self.assertEqual(by_sid[UUID_A]["decision"], "go")
        self.assertEqual(by_sid[UUID_B]["decision"], "kept_changed")
        self.assertEqual(by_sid[UUID_B]["reason"], "extra_file")

        rc_p, out_p, err_p = self.e.prune(rec["id"])
        self.assertEqual(rc_p, 0, err_p)
        self.assertEqual(out_p["deleted"], len(p_ok))
        self.assertEqual(out_p["kept_changed"], len(p_add))
        self.assertFalse(os.path.exists(db_ok))
        self.assertFalse(os.path.exists(br_ok))
        self.assertTrue(os.path.exists(db_add))
        self.assertTrue(os.path.exists(extra_j))


# spec: specs/ap/archive.md#R58
class ClosedKeptBeforeTest(unittest.TestCase):
    def setUp(self):
        self._td = tempfile.TemporaryDirectory(prefix="ap-closed-")
        self.e = PolicyEnv(self._td.name)

    def tearDown(self):
        self._td.cleanup()

    def _upload_and_prune_pass(self, ap, now_dt, cls="session-records", remote_store=None):
        import io
        import tarfile

        if remote_store is None:
            remote_store = {}

        def fake_stream(manifest, rows, mtime, recipient, dest, **_kw):
            buf = io.BytesIO()
            with tarfile.open(fileobj=buf, mode="w|", format=tarfile.PAX_FORMAT) as tf:
                ti = tarfile.TarInfo(ap.MANIFEST_MEMBER)
                ti.size = len(manifest)
                ti.mode = 0o600
                tf.addfile(ti, io.BytesIO(manifest))
                for r in rows:
                    with open("/" + r["path"], "rb") as f:
                        data = f.read()
                    ti = tarfile.TarInfo(r["path"])
                    ti.size = len(data)
                    ti.mode = 0o600
                    ti.mtime = r["mtime_ns"] / 1e9
                    tf.addfile(ti, io.BytesIO(data))
            blob = buf.getvalue()
            remote_store[dest] = blob
            return True, hashlib.md5(blob).hexdigest(), len(blob), None

        def fake_list(remote, directory):
            prefix = f"{remote}:{directory}/"
            out = []
            for dest, blob in sorted(remote_store.items()):
                if dest.startswith(prefix):
                    name = dest[len(prefix):]
                    out.append({"Name": name, "Size": len(blob), "ID": "id-" + name,
                                "Hashes": {"md5": hashlib.md5(blob).hexdigest()}})
            return out

        def fake_read_back(rec, remote, key_file, consume, **_kw):
            return consume(io.BytesIO(remote_store[rec["remote"]]))

        env = self.e.env({"AP_ARCHIVE_NOW": now_dt.strftime("%Y-%m-%dT%H:%M:%SZ"), "AP_ARCHIVE_RECORD": "0"})
        held_states = []
        orig_state = ap.State

        def make_state():
            s = orig_state()
            held_states.append(s)
            return s

        def unlock_all():
            for s in held_states:
                s.unlock()
            held_states.clear()

        try:
            with mock.patch.dict(os.environ, env, clear=True), \
                 mock.patch.object(ap, "State", side_effect=make_state), \
                 mock.patch.object(ap, "stream", side_effect=fake_stream), \
                 mock.patch.object(ap, "list_remote", side_effect=fake_list), \
                 mock.patch.object(ap, "read_back", side_effect=fake_read_back):
                try:
                    up = ap.do_upload(cls, now_dt)
                except ap.Stop as s:
                    if s.exit_code == 0:
                        return s.line, None
                    raise
                finally:
                    unlock_all()
                rid = up["id"]
                try:
                    ap.do_check_restore(rid, self.e.rcp)
                finally:
                    unlock_all()
                pr = ap.do_prune(rid, {"--policy": "pol-1", "--client": "cli", "--agent": "ag", "--session": "s1"})
                return up, pr
        finally:
            unlock_all()

    def test_protected_and_neutral_then_live_after_24h(self):
        ap = _load_ap()
        edu_dir = os.path.join(self.e.tmp, "edu-keep")
        os.makedirs(edu_dir)
        j_prot, _ = self.e.make_session("-tmp-p", "s-prot", [{"cwd": edu_dir}])
        j_ok, _ = self.e.make_session("-tmp-p", "s-ok", [{"cwd": self.e.neutral}])
        j_live, _ = self.e.make_session("-tmp-p", "s-live-proc", [{"cwd": self.e.neutral}])
        os.makedirs(os.path.join(self.e.proc, "777"), exist_ok=True)
        cmd_p = write_file(os.path.join(self.e.proc, "777", "cmdline"), "claude\0s-live-proc\0")
        t0 = datetime.datetime(2026, 12, 20, 8, 0, 0, tzinfo=datetime.timezone.utc)
        remote_store = {}

        # Pass 1: only neutral s-ok reaches Drive; protected and live are kept by judgement before upload.
        up1, pr1 = self._upload_and_prune_pass(ap, t0, remote_store=remote_store)
        self.assertEqual(up1["sessions"], 1)
        self.assertEqual(up1["kept_judged"], 2)
        self.assertEqual(pr1["state"], "closed")
        self.assertEqual(pr1["deleted"], 1)
        self.assertEqual(pr1["kept_protected"], 0)
        self.assertFalse(os.path.exists(j_ok))
        self.assertTrue(os.path.exists(j_prot))
        self.assertTrue(os.path.exists(j_live))

        # While the live process is still running, neither s-prot nor s-live-proc is planned or uploaded.
        for dt_h in (1, 2):
            t = t0 + datetime.timedelta(hours=dt_h)
            with mock.patch.dict(os.environ, self.e.env({"AP_ARCHIVE_NOW": t.strftime("%Y-%m-%dT%H:%M:%SZ")}), clear=True):
                plan = ap.do_plan("session-records", t)
            self.assertEqual((plan["files"], plan["kept_judged"]), (0, 2))
            up_n, pr_n = self._upload_and_prune_pass(ap, t, remote_store=remote_store)
            self.assertIsNone(pr_n)
            self.assertEqual((up_n["state"], up_n["kept_judged"]), ("nothing_selected", 2))

        # Seed a closed archive covering s-prot and s-live-proc at t0 to verify the 24h kept_before cooldown.
        self.e.make_record(
            "session-records", [j_prot, j_live], state="closed",
            rid="session-records-older-3d-20261220T080000Z-cccccccc",
        )
        os.unlink(cmd_p)
        t_cd = t0 + datetime.timedelta(hours=2)
        with mock.patch.dict(os.environ, self.e.env({"AP_ARCHIVE_NOW": t_cd.strftime("%Y-%m-%dT%H:%M:%SZ")}), clear=True):
            plan_cd = ap.do_plan("session-records", t_cd)
        self.assertEqual((plan_cd["files"], plan_cd["kept_before"]), (0, 2))
        self.assertNotIn("kept_judged", plan_cd)

        # Pass 4 (24h + 1s later, process has ended): only s-live-proc goes; s-prot stays kept_before and kept_judged.
        t4 = t0 + datetime.timedelta(seconds=86401)
        with mock.patch.dict(os.environ, self.e.env({"AP_ARCHIVE_NOW": t4.strftime("%Y-%m-%dT%H:%M:%SZ")}), clear=True):
            plan4 = ap.do_plan("session-records", t4)
        self.assertEqual((plan4["sessions"], plan4["files"], plan4["kept_before"], plan4["kept_judged"]), (1, 1, 1, 1))
        up4, pr4 = self._upload_and_prune_pass(ap, t4, remote_store=remote_store)
        self.assertEqual((up4["sessions"], up4["kept_before"], up4["kept_judged"]), (1, 1, 1))
        self.assertEqual(pr4["state"], "closed")
        self.assertEqual(pr4["deleted"], 1)
        self.assertFalse(os.path.exists(j_live))
        self.assertTrue(os.path.exists(j_prot))

        # After pass 4, only s-prot remains: plan says files 0, kept_before 1, kept_judged 1.
        t5 = t4 + datetime.timedelta(days=2)
        with mock.patch.dict(os.environ, self.e.env({"AP_ARCHIVE_NOW": t5.strftime("%Y-%m-%dT%H:%M:%SZ")}), clear=True):
            plan5 = ap.do_plan("session-records", t5)
        self.assertEqual((plan5["files"], plan5["kept_before"], plan5["kept_judged"]), (0, 1, 1))


# spec: specs/ap/archive.md#R59
class JudgeVerbTest(unittest.TestCase):
    def setUp(self):
        self._td = tempfile.TemporaryDirectory(prefix="ap-judge-")
        self.e = PolicyEnv(self._td.name)

    def tearDown(self):
        self._td.cleanup()

    def test_judge_refusals_and_read_only_output(self):
        rc, out, err = self.e.run("judge", "missing-id")
        self.assertEqual((rc, out, err), (2, "", '{"error":{"code":"unknown_record"}}'))

        f_cold = write_file(os.path.join(self.e.tmp, "work-old", "a.txt"))
        r_cold = self.e.make_record("archive-cold", [f_cold])
        rc, out, err = self.e.run("judge", r_cold["id"])
        self.assertEqual((rc, out, err), (2, "", '{"error":{"code":"upload_only_class"}}'))

        _, p_sr = self.e.make_session("-tmp-p", "sr-v", [{"cwd": self.e.neutral}])
        r_ver = self.e.make_record("session-records", p_sr, state="verified")
        rc, out, err = self.e.run("judge", r_ver["id"])
        self.assertEqual((rc, out, err), (2, "", '{"error":{"code":"record_not_restorable"}}'))

        # No policy, no Drive, no backup config: judge still succeeds and changes nothing.
        self.e.set_store({"policies": {}, "archives": {}})
        os.unlink(self.e.cfg)
        j_ok, p_ok = self.e.make_session("-tmp-p", "sr-ok", [{"cwd": self.e.neutral}])
        j_edu, p_edu = self.e.make_session("-tmp-p", "sr-bad", [{"cwd": os.path.join(self.e.tmp, "edu-dir")}])
        os.makedirs(os.path.join(self.e.tmp, "edu-dir"), exist_ok=True)
        rec = self.e.make_record("session-records", p_ok + p_edu)
        with open(os.path.join(self.e.state, "log.jsonl"), "rb") as f:
            log_before = f.read()
        rc, out, err = self.e.run("judge", rec["id"])
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(j_ok))
        self.assertTrue(os.path.exists(j_edu))
        with open(os.path.join(self.e.state, "log.jsonl"), "rb") as f:
            self.assertEqual(f.read(), log_before)
        self.assertEqual(self.e.calls(), [])
        judged_path = os.path.join(self.e.state, f"{rec['id']}.judged.jsonl")
        self.assertEqual(out["path"], judged_path)
        self.assertEqual(os.stat(judged_path).st_mode & 0o777, 0o600)
        with open(judged_path, encoding="utf-8") as f:
            lines = [json.loads(ln) for ln in f if ln.strip()]
        by_dec = {ln["decision"]: ln for ln in lines}
        self.assertEqual(by_dec["go"]["reason"], "ok")
        self.assertEqual(by_dec["kept_protected"]["reason"], "cwd")
        self.assertEqual(out["decisions"]["go"]["files"], len(p_ok))
        self.assertEqual(out["decisions"]["kept_protected"]["files"], len(p_edu))

    def test_judge_matches_prune_for_every_policy_class(self):
        # 1. session-records
        _, sr_ok = self.e.make_session("-tmp-p", "s-go", [{"cwd": self.e.neutral}])
        _, sr_edu = self.e.make_session("-tmp-p", "s-edu", [{"cwd": self.e.neutral}], extra={"edu.txt": "x"})
        r_sr = self.e.make_record("session-records", sr_ok + sr_edu)

        # 2. agy-sessions
        _, _, ag_ok = self.e.make_agy("acct", UUID_A, [proto_uri_blob(f"file://{self.e.neutral}")], extra={"n.txt": "1"})
        _, _, ag_bad = self.e.make_agy("acct", UUID_B, [b"no uri"], extra={"n.txt": "2"})
        r_ag = self.e.make_record("agy-sessions", ag_ok + ag_bad)

        # 3. task-dirs
        td_ok = write_file(os.path.join(self.e.work, "ws-go", "a.txt"), "1")
        td_edu = write_file(os.path.join(self.e.work, "edu-keep", "b.txt"), "2")
        r_td = self.e.make_record("task-dirs", [td_ok, td_edu])

        # 4. evals-gt7d
        ev_ok = write_file(os.path.join(self.e.evals, "suite", "run-1", "a.txt"), "1")
        ev_gm = write_file(os.path.join(self.e.evals, "suite", "gate-mol-x", "b.txt"), "2")
        r_ev = self.e.make_record("evals-gt7d", [ev_ok, ev_gm])

        # 5. units-closed-gt7d
        un_ok = write_file(os.path.join(self.e.units, "u-go", "a.txt"), "1")
        un_base = write_file(os.path.join(self.e.units, "_base", "b.txt"), "2")
        r_un = self.e.make_record("units-closed-gt7d", [un_ok, un_base])

        # 6. deliver-reviews-gt7d
        rv_ok = write_file(os.path.join(self.e.reviews, f"{RQ_A}.md"), "1")
        rv_kept = write_file(os.path.join(self.e.reviews, "kept", f"{RQ_B}.md"), "2")
        r_rv = self.e.make_record("deliver-reviews-gt7d", [rv_ok, rv_kept])

        # 7. corpus-releases-old
        write_file(os.path.join(self.e.corpus, "current.json"),
                   json.dumps({"release_id": "rel-cur", "previous": "rel-prev"}))
        cp_ok = write_file(os.path.join(self.e.corpus, "rel-old", "db"), "1")
        cp_cur = write_file(os.path.join(self.e.corpus, "rel-cur", "db"), "2")
        r_cp = self.e.make_record("corpus-releases-old", [cp_ok, cp_cur])

        for rec in (r_sr, r_ag, r_td, r_ev, r_un, r_rv, r_cp):
            with self.subTest(cls=rec["class"]):
                rc_j, out_j, err_j = self.e.run("judge", rec["id"])
                self.assertEqual(rc_j, 0, err_j)
                rc_p, out_p, err_p = self.e.prune(rec["id"])
                self.assertEqual(rc_p, 0, err_p)
                d = out_j["decisions"]
                self.assertEqual(d["go"]["files"], out_p["deleted"])
                self.assertEqual(d["go"]["bytes"], out_p["bytes_freed"])
                self.assertEqual(d["absent"]["files"], out_p["already_absent"])
                self.assertEqual(d["kept_protected"]["files"], out_p["kept_protected"])
                self.assertEqual(d["kept_changed"]["files"], out_p["kept_changed"])
                self.assertEqual(d["kept_open"]["files"], out_p["kept_open"])
                self.assertEqual(d["kept_with_session"]["files"], out_p["kept_with_session"])
                with open(out_j["path"], encoding="utf-8") as jf:
                    junits = [json.loads(ln) for ln in jf if ln.strip()]
                for ju in junits:
                    kpath = "/" + ju["key"]
                    if rec["class"] == "session-records":
                        exists = os.path.exists(kpath + ".jsonl") or os.path.exists(kpath)
                    elif rec["class"] == "agy-sessions":
                        acct_base = os.path.dirname(kpath)
                        sid_u = os.path.basename(kpath)
                        exists = os.path.exists(os.path.join(acct_base, "conversations", f"{sid_u}.db")) \
                            or os.path.exists(os.path.join(acct_base, "brain", sid_u))
                    elif rec["class"] == "deliver-reviews-gt7d":
                        rdir = os.path.dirname(kpath)
                        rbase = os.path.basename(kpath)
                        exists = os.path.exists(kpath) or (
                            os.path.isdir(rdir) and any(n.startswith(rbase) for n in os.listdir(rdir))
                        )
                    else:
                        exists = os.path.exists(kpath)
                    if ju["decision"] == "go":
                        self.assertFalse(exists, f"judge said go but still exists: {ju}")
                    else:
                        self.assertTrue(exists, f"judge said {ju['decision']} but gone: {ju}")

    # spec: specs/ap/archive.md#R5
    # spec: specs/ap/archive.md#R59
    def test_evals_cases_and_host_cases_kept_at_judge_and_prune(self):
        c1 = write_file(os.path.join(self.e.evals, "lead", "cases", "a.json"), "case1")
        c2 = write_file(os.path.join(self.e.evals, "lead", "cases", "sub", "b.json"), "case2")
        hc_file = write_file(os.path.join(self.e.evals, "lead", "host-cases.json"), "hc")
        hc_dir = write_file(os.path.join(self.e.evals, "lead", "host-cases-2", "c.json"), "hc2")
        run_f = write_file(os.path.join(self.e.evals, "lead", "run-1", "r.txt"), "ok")
        store_f = write_file(os.path.join(self.e.evals, "lead", "run-1", "out.store", "s.txt"), "st")
        cases_old = write_file(os.path.join(self.e.evals, "lead", "cases-old", "old.txt"), "co")
        rec = self.e.make_record("evals-gt7d", [c1, c2, hc_file, hc_dir, run_f, store_f, cases_old])

        rc_j, out_j, err_j = self.e.run("judge", rec["id"])
        self.assertEqual(rc_j, 0, err_j)
        with open(out_j["path"], encoding="utf-8") as f:
            by_unit = {os.path.basename(r["key"]): r for r in (json.loads(line) for line in f if line.strip())}
        for kept in ("cases", "host-cases.json", "host-cases-2"):
            self.assertEqual(by_unit[kept]["decision"], "kept_protected")
            self.assertEqual(by_unit[kept]["reason"], "gate_mol")
        for going in ("run-1", "cases-old"):
            self.assertEqual(by_unit[going]["decision"], "go")

        rc_p, out_p, err_p = self.e.prune(rec["id"])
        self.assertEqual(rc_p, 0, err_p)
        self.assertEqual(out_p["deleted"], 3)
        self.assertEqual(out_p["kept_protected"], 4)
        for p in (c1, c2, hc_file, hc_dir):
            self.assertTrue(os.path.exists(p), p)
        for p in (run_f, store_f, cases_old):
            self.assertFalse(os.path.exists(p), p)

    # spec: specs/ap/archive.md#R26
    def test_name_protected_cache_matches_uncached(self):
        ap = _load_ap()
        base = os.path.join(self.e.tmp, "np-cmp")
        neutral_dir = os.path.join(base, "neutral", "sub")
        os.makedirs(neutral_dir)
        protected_dir = os.path.join(base, "my-edu-dir", "sub")
        os.makedirs(protected_dir)
        priv_real = os.path.join(base, "real-vault")
        os.makedirs(os.path.join(priv_real, "deep"))
        priv_link = os.path.join(base, "vault-link")
        os.symlink(priv_real, priv_link)
        priv_sibling = os.path.join(base, "real-vault2")
        os.makedirs(priv_sibling)

        mid_neutral = os.path.join(base, "mid-neutral")
        os.symlink(neutral_dir, mid_neutral)
        mid_prot = os.path.join(base, "mid-prot")
        os.symlink(protected_dir, mid_prot)
        mid_priv = os.path.join(base, "mid-priv")
        os.symlink(priv_real, mid_priv)
        mid_dangling = os.path.join(base, "mid-dangling")
        os.symlink(os.path.join(base, "missing-edu-target"), mid_dangling)

        nf1 = write_file(os.path.join(neutral_dir, "f1.txt"), "1")
        nf2 = write_file(os.path.join(neutral_dir, "f2.txt"), "2")
        nf3 = write_file(os.path.join(neutral_dir, "f3.txt"), "3")
        pf = write_file(os.path.join(protected_dir, "ok.txt"), "p")
        vf = write_file(os.path.join(priv_real, "deep", "v.txt"), "v")
        sf = write_file(os.path.join(priv_sibling, "s.txt"), "s")

        ln_neutral = os.path.join(neutral_dir, "ln-ok")
        os.symlink(nf1, ln_neutral)
        ln_prot = os.path.join(neutral_dir, "ln-prot")
        os.symlink(pf, ln_prot)
        ln_priv = os.path.join(neutral_dir, "ln-priv")
        os.symlink(vf, ln_priv)
        ln_dangling_prot = os.path.join(neutral_dir, "ln-dangling")
        os.symlink(os.path.join(protected_dir, "nope"), ln_dangling_prot)
        ln_dangling_ok = os.path.join(neutral_dir, "ln-dangling-ok")
        os.symlink(os.path.join(neutral_dir, "nope"), ln_dangling_ok)

        samples = [
            nf1, nf2, nf3, pf, vf, sf,
            os.path.join(priv_link, "deep", "v.txt"),
            os.path.join(priv_real, "deep", "v.txt"),
            priv_link, priv_real,
            os.path.join(mid_neutral, "f1.txt"),
            os.path.join(mid_prot, "ok.txt"),
            os.path.join(mid_priv, "deep", "v.txt"),
            os.path.join(mid_dangling, "x.txt"),
            os.path.join(mid_neutral, "ln-prot"),
            os.path.join(mid_neutral, "missing.txt"),
            os.path.join(mid_prot, "missing.txt"),
            ln_neutral, ln_prot, ln_priv, ln_dangling_prot, ln_dangling_ok,
            os.path.join(neutral_dir, "module.txt"),
            os.path.join(neutral_dir, "phone.txt"),
            os.path.join(neutral_dir, "academic.txt"),
            os.path.join(neutral_dir, "acad.txt"),
            os.path.join(neutral_dir, "education.txt"),
            os.path.join(neutral_dir, "sub") + "/",
            os.path.join(neutral_dir, ".", "f1.txt"),
            os.path.join(neutral_dir, "..", "sub", "f1.txt"),
            os.path.join(mid_neutral, "..", "sub", "f1.txt"),
            nf1.lstrip("/"),
            "",
        ]

        def legacy_name_protected(path):
            if not isinstance(path, str) or not path:
                return True
            abs_p = path if path.startswith("/") else "/" + path
            try:
                real_p = os.path.realpath(abs_p)
                priv = os.path.abspath(os.environ.get("AP_ARCHIVE_PRIVATE") or ap.DEFAULT_PRIVATE)
                priv_r = os.path.realpath(priv)
            except (OSError, ValueError, UnicodeError):
                return True
            for cand in (abs_p, real_p):
                if any(ap._has_protected_word(c) for c in cand.split("/")):
                    return True
            for p in (priv, priv_r):
                prefix = p if p.endswith("/") else p + "/"
                for cand in (os.path.normpath(abs_p), real_p):
                    if cand == p or cand.startswith(prefix):
                        return True
            return False

        with mock.patch.dict(os.environ, {"AP_ARCHIVE_PRIVATE": priv_link}):
            expected = [legacy_name_protected(p) for p in samples]
            uncached = [ap.name_protected(p) for p in samples]
            with ap._name_protected_cache():
                cached = [ap.name_protected(p) for p in samples]
            self.assertEqual(uncached, expected)
            self.assertEqual(cached, expected)

            # Verify parent directory realpath and private root are reused across regular files.
            orig_realpath = os.path.realpath
            rp_calls = []

            def counting_realpath(p):
                rp_calls.append(p)
                return orig_realpath(p)

            with mock.patch.object(ap.os.path, "realpath", side_effect=counting_realpath), \
                 ap._name_protected_cache():
                self.assertFalse(ap.name_protected(nf1))
                self.assertFalse(ap.name_protected(nf2))
                self.assertFalse(ap.name_protected(nf3))
            self.assertEqual(rp_calls.count(priv_link), 1)
            self.assertEqual(rp_calls.count(neutral_dir), 1)

    # spec: specs/ap/archive.md#R26
    def test_parent_swapped_for_link_after_judgement_deletes_nothing(self):
        unit_dir = os.path.join(self.e.evals, "suite", "run-swap")
        target_file = write_file(os.path.join(unit_dir, "keep.txt"), "important")
        moved_dir = os.path.join(self.e.evals, "suite", "moved-swap-target")
        rec = self.e.make_record("evals-gt7d", [target_file])

        ap = _load_ap()
        orig_prune_session = ap.prune_session
        orig_state = ap.State
        held_states = []
        swapped = {"done": False, "cached": False}

        def make_state():
            s = orig_state()
            held_states.append(s)
            return s

        def swap_before_delete(*args, **kwargs):
            if not swapped["done"]:
                swapped["cached"] = unit_dir in (ap._NAME_PROT_CACHE or {}).get("parents", {})
                os.rename(unit_dir, moved_dir)
                os.symlink(moved_dir, unit_dir)
                swapped["done"] = True
            return orig_prune_session(*args, **kwargs)

        try:
            with mock.patch.dict(os.environ, self.e.env(), clear=True), \
                 mock.patch.object(ap, "State", side_effect=make_state), \
                 mock.patch.object(ap, "prune_session", side_effect=swap_before_delete):
                out = ap.do_prune(rec["id"], {"--policy": "pol-1", "--client": "cli", "--agent": "ag", "--session": "s1"})
        finally:
            for s in held_states:
                s.unlock()
        self.assertTrue(swapped["done"])
        self.assertTrue(swapped["cached"])
        self.assertEqual(out["deleted"], 0)
        self.assertEqual(out["kept_changed"], 1)
        self.assertTrue(os.path.islink(unit_dir))
        self.assertTrue(os.path.exists(os.path.join(moved_dir, "keep.txt")))


# spec: specs/ap/archive.md#R5
# spec: specs/ap/archive.md#R10
# spec: specs/ap/archive.md#R26
# spec: specs/ap/archive.md#R57
# spec: specs/ap/archive.md#R58
class JudgedSelectionAndRulesTest(unittest.TestCase):
    def setUp(self):
        self._td = tempfile.TemporaryDirectory(prefix="ap-judged-sel-")
        self.e = PolicyEnv(self._td.name)
        self.now = datetime.datetime(2026, 12, 20, 8, 0, 0, tzinfo=datetime.timezone.utc)
        self.now_ts = int(self.now.timestamp())
        self.old_ts = self.now_ts - 10 * 86400

    def tearDown(self):
        self._td.cleanup()

    def _upload_capture(self, ap, cls, now=None):
        now = now or self.now
        captured = {}
        orig_state = ap.State
        held_states = []

        def make_state():
            s = orig_state()
            held_states.append(s)
            return s

        def fake_stream(manifest, rows, *args, **kwargs):
            captured["rows"] = [r["path"] for r in rows]
            captured["manifest"] = manifest
            return True, "0" * 32, len(manifest), None

        def fake_list(remote, rdir):
            return captured.get("listing", [])

        def fake_verify(state, rec, remote):
            vrec = dict(rec, state="verified", remote_id="id-1")
            state.append(vrec)
            return vrec

        try:
            with mock.patch.dict(os.environ, self.e.env({"AP_ARCHIVE_NOW": now.strftime("%Y-%m-%dT%H:%M:%SZ")}), clear=True), \
                 mock.patch.object(ap, "State", side_effect=make_state), \
                 mock.patch.object(ap, "stream", side_effect=fake_stream), \
                 mock.patch.object(ap, "list_remote", side_effect=fake_list), \
                 mock.patch.object(ap, "verify_step", side_effect=fake_verify):
                try:
                    out = ap.do_upload(cls, now)
                except ap.Stop as s:
                    if s.exit_code == 0:
                        return s.line, captured
                    raise
                return out, captured
        finally:
            for s in held_states:
                s.unlock()

    def _set_mtime(self, path, ts):
        os.utime(path, (ts, ts))

    def _make_git_repo(self, path, remote_url):
        os.makedirs(path, exist_ok=True)
        subprocess.run(["git", "-C", path, "init", "-q"], check=True, stdin=subprocess.DEVNULL)
        subprocess.run(["git", "-C", path, "remote", "add", "origin", remote_url], check=True, stdin=subprocess.DEVNULL)

    def test_protected_words_studio_and_music_all_four_places(self):
        ap = _load_ap()
        self.assertIn("studio", ap.PROTECTED_WORDS)
        self.assertIn("music", ap.PROTECTED_WORDS)

        for word in ("studio", "music"):
            # 1. project directory name
            with self.subTest(word=word, place="project_dir"):
                td = tempfile.TemporaryDirectory(prefix="ap-pw-pd-")
                try:
                    self.e = PolicyEnv(td.name)
                    j_bad, _ = self.e.make_session(f"-tmp-{word}-proj", "s-bad", [{"cwd": self.e.neutral}])
                    j_ok, _ = self.e.make_session("-tmp-neutral-proj", "s-ok", [{"cwd": self.e.neutral}])
                    with mock.patch.dict(os.environ, self.e.env(), clear=True):
                        plan = ap.do_plan("session-records", self.now)
                    self.assertEqual((plan["sessions"], plan["kept_judged"]), (1, 1))
                    up, cap = self._upload_capture(ap, "session-records")
                    self.assertEqual((up["sessions"], up["kept_judged"]), (1, 1))
                    self.assertNotIn(ap.rel(j_bad), cap["rows"])
                    self.assertIn(ap.rel(j_ok), cap["rows"])
                    self.assertNotIn("kept_judged", ap.archive_params_from_rec(up, include_post_prune=False))
                    self.assertNotIn("kept_judged", ap.archive_params_from_rec(up, include_post_prune=True))
                finally:
                    td.cleanup()

            # 2. cwd inside session jsonl
            with self.subTest(word=word, place="session_cwd"):
                td = tempfile.TemporaryDirectory(prefix="ap-pw-cwd-")
                try:
                    self.e = PolicyEnv(td.name)
                    bad_cwd = os.path.join(self.e.tmp, f"work-{word}")
                    os.makedirs(bad_cwd)
                    j_bad, _ = self.e.make_session("-tmp-p", "s-bad", [{"cwd": bad_cwd}])
                    j_ok, _ = self.e.make_session("-tmp-p", "s-ok", [{"cwd": self.e.neutral}])
                    with mock.patch.dict(os.environ, self.e.env(), clear=True):
                        plan = ap.do_plan("session-records", self.now)
                    self.assertEqual((plan["sessions"], plan["kept_judged"]), (1, 1))
                    up, cap = self._upload_capture(ap, "session-records")
                    self.assertEqual((up["sessions"], up["kept_judged"]), (1, 1))
                    self.assertNotIn(ap.rel(j_bad), cap["rows"])
                    self.assertIn(ap.rel(j_ok), cap["rows"])
                finally:
                    td.cleanup()

            # 3. Gemini conversation file:// URI
            with self.subTest(word=word, place="agy_uri"):
                td = tempfile.TemporaryDirectory(prefix="ap-pw-agy-")
                try:
                    self.e = PolicyEnv(td.name)
                    bad_dir = os.path.join(self.e.tmp, f"dir-{word}")
                    os.makedirs(bad_dir)
                    db_bad, _, _ = self.e.make_agy("acct1", UUID_A, [proto_uri_blob(f"file://{bad_dir}")])
                    db_ok, _, _ = self.e.make_agy("acct1", UUID_B, [proto_uri_blob(f"file://{self.e.neutral}")])
                    with mock.patch.dict(os.environ, self.e.env(), clear=True):
                        plan = ap.do_plan("agy-sessions", self.now)
                    self.assertEqual((plan["sessions"], plan["kept_judged"]), (1, 1))
                    up, cap = self._upload_capture(ap, "agy-sessions")
                    self.assertEqual((up["sessions"], up["kept_judged"]), (1, 1))
                    self.assertNotIn(ap.rel(db_bad), cap["rows"])
                    self.assertIn(ap.rel(db_ok), cap["rows"])
                finally:
                    td.cleanup()

            # 4. git remote URL of the repository at session cwd
            with self.subTest(word=word, place="git_remote"):
                td = tempfile.TemporaryDirectory(prefix="ap-pw-git-")
                try:
                    self.e = PolicyEnv(td.name)
                    repo_bad = os.path.join(self.e.tmp, "neutral-repo")
                    self._make_git_repo(repo_bad, f"https://example.invalid/owner/{word}-repo.git")
                    j_bad, _ = self.e.make_session("-tmp-p", "s-bad", [{"cwd": repo_bad}])
                    j_ok, _ = self.e.make_session("-tmp-p", "s-ok", [{"cwd": self.e.neutral}])
                    with mock.patch.dict(os.environ, self.e.env(), clear=True):
                        plan = ap.do_plan("session-records", self.now)
                    self.assertEqual((plan["sessions"], plan["kept_judged"]), (1, 1))
                    up, cap = self._upload_capture(ap, "session-records")
                    self.assertEqual((up["sessions"], up["kept_judged"]), (1, 1))
                    self.assertNotIn(ap.rel(j_bad), cap["rows"])
                    self.assertIn(ap.rel(j_ok), cap["rows"])
                finally:
                    td.cleanup()

    def test_unjudgable_units_kept_and_neighbour_goes(self):
        ap = _load_ap()
        # 1. unreadable / broken session jsonl
        j_bad = write_file(os.path.join(self.e.roots, "projects", "-tmp-p", "s-broken.jsonl"), "{not json\n")
        j_ok, _ = self.e.make_session("-tmp-p", "s-ok", [{"cwd": self.e.neutral}])
        with mock.patch.dict(os.environ, self.e.env(), clear=True):
            plan = ap.do_plan("session-records", self.now)
        self.assertEqual((plan["sessions"], plan["kept_judged"]), (1, 1))
        up, cap = self._upload_capture(ap, "session-records")
        self.assertEqual((up["sessions"], up["kept_judged"]), (1, 1))
        self.assertNotIn(ap.rel(j_bad), cap["rows"])
        self.assertIn(ap.rel(j_ok), cap["rows"])

        # 2. broken agy sqlite database
        db_bad = write_file(
            os.path.join(self.e.agy, "acct1", ".gemini", "antigravity-cli", "conversations", f"{UUID_A}.db"),
            "not a sqlite db",
        )
        db_ok, _, _ = self.e.make_agy("acct1", UUID_B, [proto_uri_blob(f"file://{self.e.neutral}")])
        with mock.patch.dict(os.environ, self.e.env(), clear=True):
            plan_a = ap.do_plan("agy-sessions", self.now)
        self.assertEqual((plan_a["sessions"], plan_a["kept_judged"]), (1, 1))
        up_a, cap_a = self._upload_capture(ap, "agy-sessions")
        self.assertEqual((up_a["sessions"], up_a["kept_judged"]), (1, 1))
        self.assertNotIn(ap.rel(db_bad), cap_a["rows"])
        self.assertIn(ap.rel(db_ok), cap_a["rows"])

        # 3. git failure at session cwd
        td_g = tempfile.TemporaryDirectory(prefix="ap-git-fail-")
        try:
            e2 = PolicyEnv(td_g.name)
            self.e = e2
            repo_fail = os.path.join(e2.tmp, "repo-fail")
            os.makedirs(repo_fail)
            write_file(os.path.join(repo_fail, ".git"), "gitdir: /nonexistent/broken/gitdir\n")
            j_fail, _ = e2.make_session("-tmp-p", "s-fail", [{"cwd": repo_fail}])
            j_ok2, _ = e2.make_session("-tmp-p", "s-ok2", [{"cwd": e2.neutral}])
            with mock.patch.dict(os.environ, e2.env(), clear=True):
                plan_g = ap.do_plan("session-records", self.now)
            self.assertEqual((plan_g["sessions"], plan_g["kept_judged"]), (1, 1))
            up_g, cap_g = self._upload_capture(ap, "session-records")
            self.assertEqual((up_g["sessions"], up_g["kept_judged"]), (1, 1))
            self.assertNotIn(ap.rel(j_fail), cap_g["rows"])
            self.assertIn(ap.rel(j_ok2), cap_g["rows"])
        finally:
            td_g.cleanup()

    def test_unit_open_in_process_kept_then_taken_after_exit(self):
        ap = _load_ap()
        j_open, _ = self.e.make_session("-tmp-p", "s-open", [{"cwd": self.e.neutral}])
        j_ok, _ = self.e.make_session("-tmp-p", "s-ok", [{"cwd": self.e.neutral}])
        fd_dir = os.path.join(self.e.proc, "901", "fd")
        os.makedirs(fd_dir, exist_ok=True)
        fd_link = os.path.join(fd_dir, "3")
        os.symlink(j_open, fd_link)

        with mock.patch.dict(os.environ, self.e.env(), clear=True):
            plan1 = ap.do_plan("session-records", self.now)
        self.assertEqual((plan1["sessions"], plan1["kept_judged"]), (1, 1))
        up1, cap1 = self._upload_capture(ap, "session-records")
        self.assertEqual((up1["sessions"], up1["kept_judged"]), (1, 1))
        self.assertNotIn(ap.rel(j_open), cap1["rows"])
        self.assertIn(ap.rel(j_ok), cap1["rows"])

        os.unlink(fd_link)
        with mock.patch.dict(os.environ, self.e.env(), clear=True):
            plan2 = ap.do_plan("session-records", self.now)
        self.assertEqual(plan2["sessions"], 1)
        self.assertNotIn("kept_judged", plan2)
        up2, cap2 = self._upload_capture(ap, "session-records")
        self.assertEqual(up2["sessions"], 1)
        self.assertNotIn("kept_judged", up2)
        self.assertIn(ap.rel(j_open), cap2["rows"])

    def test_ages_agy_1d_and_claude_3d(self):
        ap = _load_ap()
        self.assertEqual(ap.CLASSES["agy-sessions"]["days"], 1)
        self.assertEqual(ap.CLASSES["session-records"]["days"], 3)

        # Gemini (agy-sessions): 1d - 1s stays, 1d + 1s goes
        db_young, _, p_young = self.e.make_agy("acct1", UUID_A, [proto_uri_blob(f"file://{self.e.neutral}")])
        for p in p_young:
            self._set_mtime(p, self.now_ts - 86400 + 1)
        db_old, _, p_old = self.e.make_agy("acct1", UUID_B, [proto_uri_blob(f"file://{self.e.neutral}")])
        for p in p_old:
            self._set_mtime(p, self.now_ts - 86400 - 1)
        with mock.patch.dict(os.environ, self.e.env({"AP_ARCHIVE_NOW": self.now.strftime("%Y-%m-%dT%H:%M:%SZ")}), clear=True):
            pa = ap.do_plan("agy-sessions", self.now)
        self.assertEqual((pa["sessions"], pa["cutoff"]), (1, "2026-12-19T08:00:00Z"))

        # Claude (session-records): 3d - 1s stays, 3d + 1s goes
        j_young, _ = self.e.make_session("-tmp-p", "s-young", [{"cwd": self.e.neutral}])
        self._set_mtime(j_young, self.now_ts - 3 * 86400 + 1)
        j_old, _ = self.e.make_session("-tmp-p", "s-old", [{"cwd": self.e.neutral}])
        self._set_mtime(j_old, self.now_ts - 3 * 86400 - 1)
        with mock.patch.dict(os.environ, self.e.env({"AP_ARCHIVE_NOW": self.now.strftime("%Y-%m-%dT%H:%M:%SZ")}), clear=True):
            ps = ap.do_plan("session-records", self.now)
        self.assertEqual((ps["sessions"], ps["cutoff"]), (1, "2026-12-17T08:00:00Z"))

    def test_oldest_first_stops_judging_when_bounds_filled_and_snapshots_once(self):
        ap = _load_ap()
        edu_dir = os.path.join(self.e.tmp, "edu-keep")
        os.makedirs(edu_dir)
        # 5 units oldest to newest: s0 (protected), s1 (ok), s2 (ok), s3 (ok), s4 (ok)
        specs = [
            ("s0", edu_dir, self.old_ts - 500),
            ("s1", self.e.neutral, self.old_ts - 400),
            ("s2", self.e.neutral, self.old_ts - 300),
            ("s3", self.e.neutral, self.old_ts - 200),
            ("s4", self.e.neutral, self.old_ts - 100),
        ]
        for sid, cwd, ts in specs:
            j, _ = self.e.make_session("-tmp-p", sid, [{"cwd": cwd}])
            self._set_mtime(j, ts)

        counts = {"judge": 0, "snap": 0, "open": 0}
        orig_judge = ap._judge_policy_unit
        orig_snap = ap.proc_snapshot
        orig_open = ap.open_inodes

        def c_judge(*a, **kw):
            counts["judge"] += 1
            return orig_judge(*a, **kw)

        def c_snap(*a, **kw):
            counts["snap"] += 1
            return orig_snap(*a, **kw)

        def c_open(*a, **kw):
            counts["open"] += 1
            return orig_open(*a, **kw)

        env = self.e.env({"AP_ARCHIVE_MAX_FILES": "2"})
        with mock.patch.dict(os.environ, env, clear=True), \
             mock.patch.object(ap, "_judge_policy_unit", side_effect=c_judge), \
             mock.patch.object(ap, "proc_snapshot", side_effect=c_snap), \
             mock.patch.object(ap, "open_inodes", side_effect=c_open):
            plan = ap.do_plan("session-records", self.now)

        self.assertEqual(plan["sessions"], 2)
        self.assertEqual(plan["kept_judged"], 1)
        self.assertEqual(plan["left_sessions"], 2)
        self.assertEqual(counts["judge"], 3)
        self.assertEqual(counts["snap"], 1)
        self.assertEqual(counts["open"], 1)

    def test_upload_drops_unit_changed_between_judgement_and_send(self):
        ap = _load_ap()
        j_race, _ = self.e.make_session("-tmp-p", "s-race", [{"cwd": self.e.neutral}])
        j_ok, _ = self.e.make_session("-tmp-p", "s-ok", [{"cwd": self.e.neutral}])
        self._set_mtime(j_race, self.old_ts - 10)
        self._set_mtime(j_ok, self.old_ts)
        orig_read = ap.read_session

        def mutate_before_read(files, *a, **kw):
            if any(p == j_race for p, _ in files):
                with open(j_race, "a", encoding="utf-8") as f:
                    f.write(json.dumps({"cwd": self.e.neutral}) + "\n")
                self._set_mtime(j_race, self.old_ts - 5)
            return orig_read(files, *a, **kw)

        with mock.patch.object(ap, "read_session", side_effect=mutate_before_read):
            up, cap = self._upload_capture(ap, "session-records")
        self.assertEqual(up["sessions"], 1)
        self.assertNotIn(ap.rel(j_race), cap["rows"])
        self.assertIn(ap.rel(j_ok), cap["rows"])


if __name__ == "__main__":
    unittest.main()
