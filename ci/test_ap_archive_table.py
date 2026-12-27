#!/usr/bin/env python3
"""Table test of scripts/ap-archive do_prune keep rules (R26, R60).

One parametrised table over reason x class x moment (m1 before run, m2 after
judgement and before first unlink, m3 after first unlink of that unit, m4 when
a cut prune is taken up again with the mark present). Uses helpers from
ci/test_ap_archive_keeps.py without copying them. Pass -v to print the table.
"""
import errno
import importlib.machinery
import importlib.util
import json
import os
import shutil
import sys
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
TOOL = os.path.join(REPO, "scripts", "ap-archive")
VERBOSE = "-v" in sys.argv or "--verbose" in sys.argv


def _load(name, path):
    loader = importlib.machinery.SourceFileLoader(name, path)
    spec = importlib.util.spec_from_loader(name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


keeps = _load("test_ap_archive_keeps", os.path.join(HERE, "test_ap_archive_keeps.py"))
ArchiveEnv = keeps.ArchiveEnv
write_file = keeps.write_file
set_dir_old = keeps.set_dir_old

CLASSES = ("session-records", "task-dirs")
MOMENTS = ("m1", "m2", "m3", "m4")

# (reason, class, moment) -> (expect, note)
# expect:
#   "kept_protected"    - all remaining files stay under kept_protected
#   "kept_with_session" - all remaining files stay under kept_with_session
#   "kept_changed"      - all remaining files stay (1 kept_changed + rest kept_with_session)
#   "kept_open"         - all remaining files stay (1 kept_open + rest kept_with_session)
#   "kept_held"         - all remaining files stay under kept_with_session, kept_held == remaining
#   "kept_held_all"     - held_above on task-dirs: work_root held, neighbour kept too
#   "gone"              - all remaining files deleted (0 kept)
#   "file_absent"       - one file already_absent, remaining files deleted
#   "unit_absent"       - all unit files already_absent, 0 deleted from unit
#   "n/a"               - does not apply (reason in note)
# Any note starting with "KNOWN:" records a gap the program does not currently catch.
_CWD_NA = ("n/a", "task-dirs has no session record with cwd")
_TD_ONLY_NA = ("n/a", "only checked for task-dirs in R40")
_FIXED_PATH_NA = ("n/a", "manifest path is fixed at upload")
_NOTHING_NA = ("n/a", "no condition exists to turn true mid-run")


def _build_table():
    t = {}

    def put(reason, cls, mapping):
        for m in MOMENTS:
            t[(reason, cls, m)] = mapping[m]

    def all_m(expect, note=""):
        return {m: (expect, note) for m in MOMENTS}

    def m1_only(expect, note_rest=_FIXED_PATH_NA[1]):
        return {"m1": (expect, ""), "m2": ("n/a", note_rest), "m3": ("n/a", note_rest), "m4": ("n/a", note_rest)}

    def cwd_row(reason, dynamic_m2_m3, known_note=""):
        if dynamic_m2_m3:
            s = all_m("kept_protected")
        else:
            s = {
                "m1": ("kept_protected", ""),
                "m2": ("gone", f"KNOWN: {known_note}"),
                "m3": ("gone", f"KNOWN: {known_note}"),
                "m4": ("kept_protected", ""),
            }
        put(reason, "session-records", s)
        put(reason, "task-dirs", all_m(*_CWD_NA))

    # Protected words in path (rule N)
    for r in ("name_unit", "name_dir_below", "name_file"):
        for c in CLASSES:
            put(r, c, m1_only("kept_protected"))

    # Private roots (rule N)
    for r, label in (("private_default", "DEFAULT_PRIVATE"), ("private_env", "AP_ARCHIVE_PRIVATE")):
        put(r, "session-records", {
            "m1": ("kept_protected", ""),
            "m2": ("gone", f"KNOWN: {label} is not re-checked after _judge_session"),
            "m3": ("gone", f"KNOWN: {label} is not re-checked after first unlink"),
            "m4": ("kept_protected", ""),
        })
        put(r, "task-dirs", {
            "m1": ("kept_protected", ""),
            "m2": ("gone", f"KNOWN: {label} is not re-checked after task_dir_protected_now"),
            "m3": ("gone", f"KNOWN: {label} is not re-checked after first unlink"),
            "m4": ("kept_protected", ""),
        })

    # Reached through a link (O_NOFOLLOW)
    # m1/m4: lsdir fails on symlink dir (kept_protected; walk_parent returns "changed" so m4's unlinked a.txt isn't counted absent).
    # m2/m3: probe sees every row below the symlink dir as "changed" (s1.jsonl stays kept_with_session).
    put("symlink", "session-records", {
        "m1": ("kept_protected", "lsdir rejects symlink dir"),
        "m2": ("kept_changed_dir", "2 rows below symlink dir changed, s1.jsonl kept_with_session"),
        "m3": ("kept_changed", "b.txt changed, s1.jsonl kept_with_session"),
        "m4": ("kept_protected_sym_m4", "lsdir rejects symlink dir; walk_parent hides unlinked a.txt"),
    })
    put("symlink", "task-dirs", {
        "m1": ("kept_protected", "lsdir rejects symlink dir"),
        "m2": ("kept_changed_dir", "both rows below symlink dir changed"),
        "m3": ("kept_changed", "b.txt changed"),
        "m4": ("kept_protected_sym_m4", "lsdir rejects symlink dir; walk_parent hides unlinked a.txt"),
    })

    # Repository inside (rule G) & unreadable part inside (rule G)
    for r in ("repo_clone", "repo_linked_wt", "repo_submodule", "repo_bare", "repo_damaged", "unreadable"):
        put(r, "session-records", {
            "m1": ("kept_protected", ""),
            "m2": ("kept_protected", ""),
            "m3": ("gone", "KNOWN: rule G is not re-checked after the first unlink of a session"),
            "m4": ("kept_protected", ""),
        })
        put(r, "task-dirs", {
            "m1": ("kept_protected", ""),
            "m2": ("gone", "KNOWN: rule G is not re-checked after task_dir_protected_now"),
            "m3": ("gone", "KNOWN: rule G is not re-checked after the first unlink of a task dir"),
            "m4": ("kept_protected", ""),
        })

    # Session cwd rules (rule N / P / record checks)
    cwd_row("cwd_name", dynamic_m2_m3=True)
    cwd_row("cwd_remote", dynamic_m2_m3=False,
            known_note="repo_protected(cwd) is not re-run when .jsonl is unchanged")
    cwd_row("cwd_common_dir", dynamic_m2_m3=False,
            known_note="repo_protected(cwd) is not re-run when .jsonl is unchanged")
    cwd_row("cwd_outer_repo", dynamic_m2_m3=False,
            known_note="repo_protected(cwd) is not re-run when .jsonl is unchanged")
    cwd_row("cwd_missing", dynamic_m2_m3=True)
    cwd_row("cwd_dir_gone", dynamic_m2_m3=False)
    for r in ("cwd_dir_gone",):
        put(r, "session-records", all_m("gone"))
    cwd_row("cwd_dir_gone_name", dynamic_m2_m3=True)
    cwd_row("cwd_dir_gone_parent_repo", dynamic_m2_m3=False,
            known_note="repo_protected(nearest_parent) is not re-run when .jsonl is unchanged")
    cwd_row("cwd_dir_gone_parent_link", dynamic_m2_m3=False,
            known_note="nearest parent realpath is not re-run when .jsonl is unchanged")
    cwd_row("cwd_relative", dynamic_m2_m3=True)

    # Broken line & own .jsonl gone
    put("broken_line", "session-records", all_m("kept_protected"))
    put("broken_line", "task-dirs", all_m(*_CWD_NA))
    put("own_jsonl_gone", "session-records", all_m("kept_protected"))
    put("own_jsonl_gone", "task-dirs", all_m(*_CWD_NA))

    # Held paths (R60)
    held_known_m2 = "held-paths.json is read once at start of do_prune"
    held_known_m3 = "held-paths.json is read once at start of do_prune"
    for c in CLASSES:
        put("held_equal", c, {
            "m1": ("kept_held", ""),
            "m2": ("gone", f"KNOWN: {held_known_m2}"),
            "m3": ("gone", f"KNOWN: {held_known_m3}"),
            "m4": ("kept_held", ""),
        })
    put("held_above", "session-records", {
        "m1": ("kept_held", ""),
        "m2": ("gone", f"KNOWN: {held_known_m2}"),
        "m3": ("gone", f"KNOWN: {held_known_m3}"),
        "m4": ("kept_held", ""),
    })
    put("held_above", "task-dirs", {
        "m1": ("kept_held_all", "work_root is shared so neighbour is also below H"),
        "m2": ("gone", f"KNOWN: {held_known_m2}"),
        "m3": ("gone", f"KNOWN: {held_known_m3}"),
        "m4": ("kept_held_all", "work_root is shared so neighbour is also below H"),
    })
    put("held_below", "session-records",
        all_m("n/a", "R60 rule (3) holds empty subpath below unit only for task-dirs"))
    put("held_below", "task-dirs", {
        "m1": ("kept_held", ""),
        "m2": ("gone", f"KNOWN: {held_known_m2}"),
        "m3": ("gone", f"KNOWN: {held_known_m3}"),
        "m4": ("kept_held", ""),
    })

    # Open file (/proc/*/fd)
    put("open_file", "session-records", {
        "m1": ("kept_open", ""),
        "m2": ("kept_open", ""),
        "m3": ("kept_open_last_only", "KNOWN: per-file delete loop checks only the current file, so b.txt goes before open s1.jsonl"),
        "m4": ("kept_open", ""),
    })
    put("open_file", "task-dirs", all_m("kept_open"))

    # Process cwd, open intent, active hold (task-dirs only, R40)
    for r in ("proc_cwd", "intent_open", "hold_active"):
        put(r, "session-records", all_m(*_TD_ONLY_NA))
        put(r, "task-dirs", {
            "m1": ("kept_with_session", ""),
            "m2": ("gone", "KNOWN: task_dir_protected_now is not re-run after judgement"),
            "m3": ("gone", "KNOWN: task_dir_protected_now is not re-run after first unlink"),
            "m4": ("kept_with_session", ""),
        })

    # File changed / absent / unit absent / nothing
    for c in CLASSES:
        put("file_changed", c, all_m("kept_changed"))
        put("file_absent", c, all_m("file_absent"))
        put("unit_absent", c, all_m("unit_absent"))
        put("nothing", c, {
            "m1": ("gone", ""),
            "m2": ("n/a", _NOTHING_NA[1]),
            "m3": ("n/a", _NOTHING_NA[1]),
            "m4": ("gone", ""),
        })

    return t


TABLE = _build_table()
REASONS = list(dict.fromkeys(r for r, _, _ in TABLE))
_REPORT = []


def _set_held(e, paths):
    write_file(os.path.join(e.state, "held-paths.json"),
               json.dumps({"schema_version": 1, "held": list(paths)}) + "\n", mode=0o600)


def _rewrite_old(path, text):
    st = os.lstat(path)
    write_file(path, text, mtime=st.st_mtime)


# Where `prune --policy` differs from `--owner-word`:
# - m1/m4: ONLY in bucket name (R60): held paths count `kept_protected` (reason "held") under policy/judge.
# - m2: `_walk_unit_extra` catches symlink / repo / unreadable right after judgement (bucket or kept-vs-gone).
# - m3 open_file: R57 uses `proc_once_per_unit=True` (refreshes open_inodes once per unit and at most once/s).
POLICY_EXPECT_OVERRIDES = {
    ("held_equal", "session-records", "m1"): ("kept_held_prot", ""),
    ("held_equal", "session-records", "m4"): ("kept_held_prot", ""),
    ("held_equal", "task-dirs", "m1"): ("kept_held_prot", ""),
    ("held_equal", "task-dirs", "m4"): ("kept_held_prot", ""),
    ("held_above", "session-records", "m1"): ("kept_held_prot", ""),
    ("held_above", "session-records", "m4"): ("kept_held_prot", ""),
    ("held_above", "task-dirs", "m1"): ("kept_held_all_prot", "work_root is shared so neighbour is also below H"),
    ("held_above", "task-dirs", "m4"): ("kept_held_all_prot", "work_root is shared so neighbour is also below H"),
    ("held_below", "task-dirs", "m1"): ("kept_held_prot", ""),
    ("held_below", "task-dirs", "m4"): ("kept_held_prot", ""),
    ("symlink", "session-records", "m2"): (
        "kept_changed_all", "KNOWN: _walk_unit_extra catches symlink before probe (3 kept_changed vs 2+1)"),
    ("open_file", "session-records", "m3"): (
        "gone", "KNOWN: R57 proc_once_per_unit skips open_inodes refresh between files (<1s); owner-word keeps s1.jsonl"),
    ("open_file", "task-dirs", "m3"): (
        "gone", "KNOWN: R57 proc_once_per_unit skips open_inodes refresh between files (<1s); owner-word keeps b.txt"),
}
for _r in ("repo_clone", "repo_linked_wt", "repo_submodule", "repo_bare", "repo_damaged", "unreadable"):
    POLICY_EXPECT_OVERRIDES[(_r, "session-records", "m2")] = (
        "kept_changed_all", "KNOWN: _walk_unit_extra catches extra files/unreadable before rule G check")
    POLICY_EXPECT_OVERRIDES[(_r, "task-dirs", "m2")] = (
        "kept_changed_all", "KNOWN: _walk_unit_extra keeps unit; owner-word deletes (rule G not re-checked)")


def _policy_expect(reason, cls, moment, expect, note):
    return POLICY_EXPECT_OVERRIDES.get((reason, cls, moment), (expect, note))


def _judge_expect(expect):
    return {
        "gone": "go",
        "file_absent": "go",
        "unit_absent": "absent",
        "kept_protected": "kept_protected",
        "kept_protected_sym_m4": "kept_protected",
        "kept_held": "kept_protected",
        "kept_held_prot": "kept_protected",
        "kept_held_all": "kept_protected",
        "kept_held_all_prot": "kept_protected",
        "kept_with_session": "kept_with_session",
        "kept_changed": "kept_changed",
        "kept_changed_dir": "kept_changed",
        "kept_open": "kept_open",
        "kept_open_last_only": "kept_open",
    }[expect]


def _setup_case(e, ap, reason, cls, moment):
    """Build unit + neutral neighbour, upload+verify, return (rid, ctx, pre_fn, mutate_fn, extra_patches)."""
    neutral_cwd = os.path.join(e.tmp, "neutral-cwd")
    os.makedirs(neutral_cwd, exist_ok=True)
    ctx = {"extra_env": {}, "patches": [], "scandir_deny": None, "intent_objs": [], "hold_objs": []}

    # Build unit & neutral neighbour before upload.
    if cls == "session-records":
        proj = "-root-workspace-edu-target" if reason == "name_unit" else "-root-workspace-target"
        sub_a = "edu/a.txt" if reason == "name_dir_below" else ("edu.txt" if reason == "name_file" else "a.txt")
        cwd_dir = neutral_cwd
        line = {"cwd": neutral_cwd}
        if moment == "m1":
            if reason == "cwd_name":
                cwd_dir = os.path.join(e.tmp, "edu-cwd")
                os.makedirs(cwd_dir, exist_ok=True)
                line = {"cwd": cwd_dir}
            elif reason == "cwd_remote":
                cwd_dir = e.init_repo(os.path.join(e.tmp, "cwd-rem"))
                e.git(["remote", "add", "origin", "https://example.com/edu-repo.git"], cwd=cwd_dir)
                line = {"cwd": cwd_dir}
            elif reason == "cwd_common_dir":
                edu_main = e.init_repo(os.path.join(e.tmp, "edu-main"))
                cwd_dir = os.path.join(e.tmp, "neutral-wt")
                e.git(["worktree", "add", "-b", "br", cwd_dir], cwd=edu_main)
                line = {"cwd": cwd_dir}
            elif reason == "cwd_outer_repo":
                outer = e.init_repo(os.path.join(e.tmp, "neutral-outer"))
                e.git(["remote", "add", "origin", "https://example.com/edu-outer.git"], cwd=outer)
                cwd_dir = e.init_repo(os.path.join(outer, "inner"))
                line = {"cwd": cwd_dir}
            elif reason == "cwd_missing":
                line = {"msg": "no cwd"}
            elif reason == "cwd_dir_gone":
                cwd_dir = os.path.join(e.tmp, "gone-cwd")
                os.makedirs(cwd_dir, exist_ok=True)
                line = {"cwd": cwd_dir}
            elif reason == "cwd_dir_gone_name":
                cwd_dir = os.path.join(e.tmp, "edu-gone-cwd")
                os.makedirs(cwd_dir, exist_ok=True)
                line = {"cwd": cwd_dir}
            elif reason == "cwd_dir_gone_parent_repo":
                par = e.init_repo(os.path.join(e.tmp, "gone-par-repo"))
                e.git(["remote", "add", "origin", "https://example.com/edu-repo.git"], cwd=par)
                cwd_dir = os.path.join(par, "gone-wt")
                os.makedirs(cwd_dir, exist_ok=True)
                line = {"cwd": cwd_dir}
                ctx["cwd_parent"] = par
            elif reason == "cwd_dir_gone_parent_link":
                edu_real = os.path.join(e.tmp, "edu-real-par")
                os.makedirs(edu_real, exist_ok=True)
                par_link = os.path.join(e.tmp, "neutral-link-par")
                os.symlink(edu_real, par_link)
                cwd_dir = os.path.join(par_link, "gone-wt")
                os.makedirs(cwd_dir, exist_ok=True)
                line = {"cwd": cwd_dir}
                ctx["cwd_parent"] = par_link
            elif reason == "cwd_relative":
                cwd_dir = os.path.join(e.tmp, "plain-rel")
                os.makedirs(cwd_dir, exist_ok=True)
                line = {"cwd": "plain-rel"}
            elif reason == "broken_line":
                line = "{not json"
        jpath = e.make_session(proj, "s1", [line], extra_files={sub_a: "aa", "b.txt": "bb"})
        j_nb = e.make_session("-root-workspace-neutral", "sn", [{"cwd": neutral_cwd}])
        unit_dir = os.path.join(e.root_a, "projects", proj, "s1")
        unit_key = ap.rel(unit_dir)
        nb_key = ap.rel(os.path.join(e.root_a, "projects", "-root-workspace-neutral", "sn"))
        files = [os.path.join(unit_dir, sub_a), os.path.join(unit_dir, "b.txt"), jpath]
        nb_files = [j_nb]
        if reason in ("cwd_remote", "cwd_common_dir", "cwd_outer_repo", "cwd_dir_gone",
                      "cwd_dir_gone_parent_repo", "cwd_dir_gone_parent_link") and moment != "m1":
            # Make a dedicated neutral dir for this session's cwd before upload.
            if reason == "cwd_outer_repo":
                outer = os.path.join(e.tmp, "neutral-outer")
                cwd_dir = os.path.join(outer, "inner")
            elif reason == "cwd_common_dir":
                cwd_dir = os.path.join(e.tmp, "cwd-wt-slot")
            elif reason == "cwd_remote":
                cwd_dir = e.init_repo(os.path.join(e.tmp, "cwd-rem"))
            elif reason == "cwd_dir_gone_parent_repo":
                par = e.init_repo(os.path.join(e.tmp, "gone-par-repo"))
                cwd_dir = os.path.join(par, "gone-wt")
                ctx["cwd_parent"] = par
            elif reason == "cwd_dir_gone_parent_link":
                par = os.path.join(e.tmp, "neutral-link-par")
                os.makedirs(par, exist_ok=True)
                cwd_dir = os.path.join(par, "gone-wt")
                ctx["cwd_parent"] = par
            else:
                cwd_dir = os.path.join(e.tmp, "gone-cwd")
            os.makedirs(cwd_dir, exist_ok=True)
            write_file(jpath, json.dumps({"cwd": cwd_dir}) + "\n")
        if reason == "cwd_relative":
            ctx["cwd"] = e.tmp
        ctx["cwd_dir"] = cwd_dir
        ctx["jpath"] = jpath
    else:
        tname = "ws-edu-target" if reason == "name_unit" else "ws-target"
        sub_a = "edu/a.txt" if reason == "name_dir_below" else ("edu.txt" if reason == "name_file" else "a.txt")
        unit_dir = os.path.join(e.work, tname)
        files = [
            write_file(os.path.join(unit_dir, sub_a), "aa"),
            write_file(os.path.join(unit_dir, "b.txt"), "bb"),
        ]
        nb_files = [write_file(os.path.join(e.work, "ws-neighbor", "n.txt"), "nn")]
        unit_key = ap.rel(unit_dir)
        nb_key = ap.rel(os.path.join(e.work, "ws-neighbor"))

    ctx.update({"unit_dir": unit_dir, "unit_key": unit_key, "nb_key": nb_key, "files": files, "nb_files": nb_files})

    if reason == "private_default":
        priv = os.path.dirname(unit_dir) if cls == "session-records" else unit_dir
        ctx["priv"] = priv
    elif reason == "private_env":
        priv = os.path.dirname(unit_dir) if cls == "session-records" else unit_dir
        ctx["priv"] = priv

    rid = e.upload_and_verify(cls)

    if moment == "m4":
        os.unlink(files[0])
        write_file(os.path.join(e.state, f"{rid}.started.jsonl"), json.dumps(unit_key) + "\n", mode=0o600)

    def _mutate():
        f_last = files[-1]
        f_live = files[1] if moment in ("m3", "m4") else files[0]
        if reason in ("name_unit", "name_dir_below", "name_file", "nothing"):
            return
        if reason == "private_default":
            ap.DEFAULT_PRIVATE = ctx["priv"]
        elif reason == "private_env":
            os.environ["AP_ARCHIVE_PRIVATE"] = ctx["priv"]
        elif reason == "symlink":
            real_copy = os.path.join(e.tmp, "sym-real")
            os.rename(unit_dir, real_copy)
            os.symlink(real_copy, unit_dir)
        elif reason == "repo_clone":
            e.init_repo(os.path.join(unit_dir, "repo"), with_remote=os.path.join(e.tmp, "rem.git"))
        elif reason == "repo_linked_wt":
            main = e.init_repo(os.path.join(e.tmp, "wt-main"), with_remote=os.path.join(e.tmp, "rem.git"))
            wt = os.path.join(unit_dir, "wt")
            e.git(["worktree", "add", "-b", "br", wt], cwd=main)
        elif reason == "repo_submodule":
            src = e.init_repo(os.path.join(e.tmp, "sub-src"), with_remote=os.path.join(e.tmp, "srem.git"))
            outer = e.init_repo(os.path.join(unit_dir, "outer"))
            e.git(["-c", "protocol.file.allow=always", "submodule", "add", src, "sub"], cwd=outer)
        elif reason == "repo_bare":
            e.git(["init", "--bare", os.path.join(unit_dir, "x.git")])
        elif reason == "repo_damaged":
            r = e.init_repo(os.path.join(unit_dir, "bad"))
            write_file(os.path.join(r, ".git", "config"), "[broken\n")
        elif reason == "unreadable":
            locked = os.path.join(unit_dir, "locked")
            os.makedirs(locked, exist_ok=True)
            ctx["scandir_deny"] = os.path.normpath(locked)
        elif reason == "cwd_name":
            if moment != "m1":
                bad = os.path.join(e.tmp, "edu-cwd")
                os.makedirs(bad, exist_ok=True)
                _rewrite_old(ctx["jpath"], json.dumps({"cwd": bad}) + "\n")
        elif reason == "cwd_remote":
            if moment != "m1":
                e.git(["remote", "add", "origin", "https://example.com/edu-repo.git"], cwd=ctx["cwd_dir"])
        elif reason == "cwd_common_dir":
            if moment != "m1":
                edu_main = e.init_repo(os.path.join(e.tmp, "edu-main"))
                shutil.rmtree(ctx["cwd_dir"])
                e.git(["worktree", "add", "-b", "br", ctx["cwd_dir"]], cwd=edu_main)
        elif reason == "cwd_outer_repo":
            if moment != "m1":
                outer = os.path.dirname(ctx["cwd_dir"])
                e.init_repo(outer)
                e.git(["remote", "add", "origin", "https://example.com/edu-outer.git"], cwd=outer)
        elif reason == "cwd_missing":
            if moment != "m1":
                _rewrite_old(ctx["jpath"], json.dumps({"msg": "no cwd"}) + "\n")
        elif reason == "cwd_dir_gone":
            shutil.rmtree(ctx["cwd_dir"])
        elif reason == "cwd_dir_gone_name":
            if moment != "m1":
                bad = os.path.join(e.tmp, "edu-gone-cwd")
                _rewrite_old(ctx["jpath"], json.dumps({"cwd": bad}) + "\n")
            else:
                shutil.rmtree(ctx["cwd_dir"])
        elif reason == "cwd_dir_gone_parent_repo":
            shutil.rmtree(ctx["cwd_dir"])
            if moment != "m1":
                e.git(["remote", "add", "origin", "https://example.com/edu-repo.git"], cwd=ctx["cwd_parent"])
        elif reason == "cwd_dir_gone_parent_link":
            shutil.rmtree(ctx["cwd_dir"])
            if moment != "m1":
                edu_real = os.path.join(e.tmp, "edu-real-par")
                os.makedirs(edu_real, exist_ok=True)
                shutil.rmtree(ctx["cwd_parent"])
                os.symlink(edu_real, ctx["cwd_parent"])
        elif reason == "cwd_relative":
            if moment != "m1":
                rel_d = os.path.join(e.tmp, "plain-rel")
                os.makedirs(rel_d, exist_ok=True)
                _rewrite_old(ctx["jpath"], json.dumps({"cwd": "plain-rel"}) + "\n")
        elif reason == "broken_line":
            if moment != "m1":
                with open(ctx["jpath"], "a", encoding="utf-8") as f:
                    f.write("{not json\n")
        elif reason == "own_jsonl_gone":
            os.unlink(ctx["jpath"])
        elif reason == "held_equal":
            _set_held(e, [unit_dir])
        elif reason == "held_above":
            _set_held(e, [os.path.dirname(unit_dir)])
        elif reason == "held_below":
            _set_held(e, [os.path.join(unit_dir, "empty-sub")])
        elif reason == "open_file":
            pfd = os.path.join(e.proc, "4242", "fd")
            os.makedirs(pfd, exist_ok=True)
            os.symlink(f_last, os.path.join(pfd, "3"))
        elif reason == "proc_cwd":
            pdir = os.path.join(e.proc, "4242")
            os.makedirs(pdir, exist_ok=True)
            os.symlink(unit_dir, os.path.join(pdir, "cwd"))
        elif reason == "intent_open":
            ctx["intent_objs"].append({
                "id": {"object_type": "intent", "native_key": "i-open"},
                "head": {"fields": {
                    "status": {"kind": "value", "value": "active"},
                    "directory": {"kind": "value", "value": unit_dir},
                }},
            })
        elif reason == "hold_active":
            ctx["hold_objs"].append({
                "id": {"object_type": "hold", "native_key": "h-act"},
                "head": {"fields": {
                    "status": {"kind": "value", "value": "active"},
                    "effect": {"kind": "value", "value": f"hold {os.path.basename(unit_dir)}"},
                }},
            })
        elif reason == "file_changed":
            write_file(f_live, "changed-content-longer\n")
        elif reason == "file_absent":
            os.unlink(f_live)
        elif reason == "unit_absent":
            for p in files:
                if os.path.lexists(p):
                    os.unlink(p)

    return rid, ctx, _mutate


def _run_case(reason, cls, moment, expect, note, way="owner-word"):
    td = tempfile.TemporaryDirectory(prefix="ap-table-")
    try:
        e = ArchiveEnv(td.name)
        ap = keeps._load_ap_archive()
        rid, ctx, mutate = _setup_case(e, ap, reason, cls, moment)
        wkey = f"w-{rid[-12:]}"
        if way == "owner-word":
            e.add_word(wkey, f"ap-archive:{cls}:{rid}")

        orig_default_priv = ap.DEFAULT_PRIVATE
        orig_scandir = os.scandir
        orig_judge = ap._judge_session
        orig_td_prot = ap.task_dir_protected_now
        orig_probe = ap.probe
        orig_ont_search = ap.ont_search_all
        fired = {"done": False}
        unit_rel = ctx["unit_key"]
        nb_rel = ctx["nb_key"]

        def fake_scandir(path="."):
            if ctx["scandir_deny"] is not None and not isinstance(path, int):
                if os.path.normpath(os.fspath(path)) == ctx["scandir_deny"]:
                    raise PermissionError(errno.EACCES, "Permission denied", ctx["scandir_deny"])
            return orig_scandir(path)

        def hook_judge(rs, key=None, started_keys=None, skipped_out=None):
            res = orig_judge(rs, key=key, started_keys=started_keys, skipped_out=skipped_out)
            if moment == "m2" and key == unit_rel and not fired["done"]:
                fired["done"] = True
                mutate()
            return res

        def hook_td_prot(abs_dir, exclusions, cwds):
            res = orig_td_prot(abs_dir, exclusions, cwds)
            if moment == "m2" and os.path.normpath(abs_dir) == ctx["unit_dir"] and not fired["done"]:
                fired["done"] = True
                mutate()
            return res

        def hook_probe(row, held, delete=False, require_single_link=False,
                       require_identity=False, expected_ctimes=None):
            res = orig_probe(row, held, delete=delete, require_single_link=require_single_link,
                             require_identity=require_identity, expected_ctimes=expected_ctimes)
            rp = row["path"]
            is_unit = rp.startswith(unit_rel + "/") or rp == unit_rel + ".jsonl"
            if moment == "m3" and delete and res == "deleted" and is_unit and not fired["done"]:
                fired["done"] = True
                mutate()
            return res

        def hook_search(ot):
            if ot == "intent":
                return list(ctx["intent_objs"])
            if ot == "hold":
                return list(ctx["hold_objs"])
            return orig_ont_search(ot)

        log_path = os.path.join(e.state, "log.jsonl")
        log_before = open(log_path, "rb").read()
        old_cwd = os.getcwd()
        env_patch = mock.patch.dict(os.environ, e.base_env(ctx["extra_env"]), clear=True)
        try:
            with env_patch, \
                 mock.patch.object(os, "scandir", side_effect=fake_scandir), \
                 mock.patch.object(ap, "_judge_session", side_effect=hook_judge), \
                 mock.patch.object(ap, "task_dir_protected_now", side_effect=hook_td_prot), \
                 mock.patch.object(ap, "probe", side_effect=hook_probe), \
                 mock.patch.object(ap, "ont_search_all", side_effect=hook_search):
                if moment in ("m1", "m4"):
                    mutate()
                if "cwd" in ctx:
                    os.chdir(ctx["cwd"])
                if way == "owner-word":
                    rec = ap.do_prune(rid, {"--owner-word": wkey, "--client": "cli", "--agent": "ag", "--session": "s1"})
                elif way == "policy":
                    with mock.patch.object(ap, "check_policy", return_value=None), \
                         mock.patch.object(ap, "check_auto_prune_gate", return_value=None), \
                         mock.patch.object(ap, "settings", return_value=(None, "testremote")), \
                         mock.patch.object(ap, "check_remote_object", return_value="remote-id-1"), \
                         mock.patch.object(ap, "finish_policy_prune", side_effect=lambda _s, r, _p, _sess: dict(r, state="closed")):
                        rec = ap.do_prune(rid, {"--policy": "pol-1", "--client": "cli", "--agent": "ag", "--session": "s1"})
                elif way == "judge":
                    rec = ap.do_judge(rid)
                else:
                    raise AssertionError(f"unknown way {way}")
        finally:
            ap.DEFAULT_PRIVATE = orig_default_priv
            os.chdir(old_cwd)

        if moment in ("m2", "m3"):
            assert fired["done"], f"hook did not fire for {(way, reason, cls, moment)}"

        files = ctx["files"]
        nb_files = ctx["nb_files"]
        n_unit = len(files)
        n_nb = len(nb_files)
        first_gone = 1 if moment in ("m3", "m4") else 0
        rem_files = files[first_gone:]
        n_rem = len(rem_files)
        unit_alive = [p for p in rem_files if os.path.exists(p)]
        nb_alive = [p for p in nb_files if os.path.exists(p)]

        if way == "judge":
            assert open(log_path, "rb").read() == log_before, f"judge changed log.jsonl for {(reason, cls, moment)}"
            exp_files_alive = n_rem - (1 if reason in ("file_absent", "own_jsonl_gone") else 0)
            if reason == "unit_absent":
                exp_files_alive = 0
            assert len(unit_alive) == exp_files_alive, f"judge deleted unit files for {(reason, cls, moment)}: {unit_alive}"
            assert len(nb_alive) == n_nb, f"judge deleted neighbour files for {(reason, cls, moment)}"
            rows_j = [json.loads(line) for line in open(rec["path"], encoding="utf-8") if line.strip()]
            by_key = {r["key"]: r for r in rows_j}
            assert unit_rel in by_key and nb_rel in by_key, f"missing keys in judged.jsonl: {by_key}"
            want_dec = _judge_expect(expect)
            if reason == "file_absent" and cls == "task-dirs" and moment == "m4":
                # task-dirs has 2 files; m4 removes files[0] and file_absent removes files[1].
                want_dec = "absent"
            got_dec = by_key[unit_rel]["decision"]
            assert got_dec == want_dec, f"judge {(reason, cls, moment)}: got={by_key[unit_rel]} want={want_dec}"
            if expect in ("kept_held_prot", "kept_held_all_prot", "kept_held", "kept_held_all"):
                assert by_key[unit_rel]["reason"] == "held", by_key[unit_rel]
                want_held = n_rem + (n_nb if expect in ("kept_held_all", "kept_held_all_prot") else 0)
                assert rec.get("kept_held", 0) == want_held, f"judge kept_held mismatch: {rec} want={want_held}"
            want_nb = "kept_protected" if expect in ("kept_held_all", "kept_held_all_prot") else "go"
            assert by_key[nb_rel]["decision"] == want_nb, f"judge nb {(reason, cls, moment)}: {by_key[nb_rel]} want={want_nb}"
            return f"judge:{got_dec}({by_key[unit_rel]['reason']})" + (f" ({note})" if note else "")

        got = {
            "deleted": rec.get("deleted", 0),
            "kept_protected": rec.get("kept_protected", 0),
            "kept_with_session": rec.get("kept_with_session", 0),
            "kept_changed": rec.get("kept_changed", 0),
            "kept_open": rec.get("kept_open", 0),
            "kept_held": rec.get("kept_held", 0),
            "already_absent": rec.get("already_absent", 0),
        }

        if expect == "kept_held_all":
            want = dict(deleted=0, kept_protected=0, kept_with_session=n_rem + n_nb,
                        kept_changed=0, kept_open=0, kept_held=n_rem + n_nb,
                        already_absent=1 if moment == "m4" else 0)
            ok_files = len(unit_alive) == n_rem and len(nb_alive) == n_nb
            label = f"kept_with_session={n_rem + n_nb},kept_held={n_rem + n_nb} (all)"
        elif expect == "kept_held_all_prot":
            want = dict(deleted=0, kept_protected=n_rem + n_nb, kept_with_session=0,
                        kept_changed=0, kept_open=0, kept_held=n_rem + n_nb,
                        already_absent=1 if moment == "m4" else 0)
            ok_files = len(unit_alive) == n_rem and len(nb_alive) == n_nb
            label = f"kept_protected={n_rem + n_nb},kept_held={n_rem + n_nb} (all)"
        else:
            ok_nb = len(nb_alive) == 0
            assert ok_nb, f"neutral neighbour survived for {(way, reason, cls, moment)}: {nb_alive} {got}"
            exp_del = n_nb + (1 if moment == "m3" else 0)
            exp_abs = 1 if moment == "m4" else 0
            if expect == "kept_protected":
                exp_abs_extra = 1 if (reason == "own_jsonl_gone") else 0
                exp_prot = n_rem - exp_abs_extra
                want = dict(deleted=exp_del, kept_protected=exp_prot, kept_with_session=0,
                            kept_changed=0, kept_open=0, kept_held=0, already_absent=exp_abs + exp_abs_extra)
                ok_files = len(unit_alive) == exp_prot
                label = f"kept_protected={exp_prot}"
            elif expect == "kept_with_session":
                want = dict(deleted=exp_del, kept_protected=0, kept_with_session=n_rem,
                            kept_changed=0, kept_open=0, kept_held=0, already_absent=exp_abs)
                ok_files = len(unit_alive) == n_rem
                label = f"kept_with_session={n_rem}"
            elif expect == "kept_held":
                want = dict(deleted=exp_del, kept_protected=0, kept_with_session=n_rem,
                            kept_changed=0, kept_open=0, kept_held=n_rem, already_absent=exp_abs)
                ok_files = len(unit_alive) == n_rem
                label = f"kept_with_session={n_rem},kept_held={n_rem}"
            elif expect == "kept_held_prot":
                want = dict(deleted=exp_del, kept_protected=n_rem, kept_with_session=0,
                            kept_changed=0, kept_open=0, kept_held=n_rem, already_absent=exp_abs)
                ok_files = len(unit_alive) == n_rem
                label = f"kept_protected={n_rem},kept_held={n_rem}"
            elif expect == "kept_changed_all":
                want = dict(deleted=exp_del, kept_protected=0, kept_with_session=0,
                            kept_changed=n_rem, kept_open=0, kept_held=0, already_absent=exp_abs)
                ok_files = len(unit_alive) == n_rem
                label = f"kept_changed={n_rem}"
            elif expect == "kept_changed":
                want = dict(deleted=exp_del, kept_protected=0, kept_with_session=n_rem - 1,
                            kept_changed=1, kept_open=0, kept_held=0, already_absent=exp_abs)
                ok_files = len(unit_alive) == n_rem
                label = f"kept_changed=1,kept_with_session={n_rem - 1}"
            elif expect == "kept_protected_sym_m4":
                want = dict(deleted=exp_del, kept_protected=n_unit, kept_with_session=0,
                            kept_changed=0, kept_open=0, kept_held=0, already_absent=0)
                ok_files = len(unit_alive) == n_rem
                label = f"kept_protected={n_unit}"
            elif expect == "kept_changed_dir":
                n_chg = 2
                n_ws = n_rem - n_chg
                want = dict(deleted=exp_del, kept_protected=0, kept_with_session=n_ws,
                            kept_changed=n_chg, kept_open=0, kept_held=0, already_absent=exp_abs)
                ok_files = len(unit_alive) == n_rem
                label = f"kept_changed={n_chg},kept_with_session={n_ws}"
            elif expect == "kept_open_last_only":
                want = dict(deleted=n_nb + n_unit - 1, kept_protected=0, kept_with_session=0,
                            kept_changed=0, kept_open=1, kept_held=0, already_absent=0)
                ok_files = unit_alive == [files[-1]]
                label = "kept_open=1,b.txt gone"
            elif expect == "kept_open":
                want = dict(deleted=exp_del, kept_protected=0, kept_with_session=n_rem - 1,
                            kept_changed=0, kept_open=1, kept_held=0, already_absent=exp_abs)
                ok_files = len(unit_alive) == n_rem
                label = f"kept_open=1,kept_with_session={n_rem - 1}"
            elif expect == "gone":
                want = dict(deleted=n_nb + n_unit - exp_abs, kept_protected=0, kept_with_session=0,
                            kept_changed=0, kept_open=0, kept_held=0, already_absent=exp_abs)
                ok_files = len(unit_alive) == 0
                label = "gone"
            elif expect == "file_absent":
                want = dict(deleted=n_nb + n_unit - exp_abs - 1, kept_protected=0, kept_with_session=0,
                            kept_changed=0, kept_open=0, kept_held=0, already_absent=exp_abs + 1)
                ok_files = len(unit_alive) == 0
                label = f"already_absent={exp_abs + 1},rest gone"
            elif expect == "unit_absent":
                want = dict(deleted=n_nb + (1 if moment == "m3" else 0), kept_protected=0, kept_with_session=0,
                            kept_changed=0, kept_open=0, kept_held=0,
                            already_absent=n_unit - (1 if moment == "m3" else 0))
                ok_files = len(unit_alive) == 0
                label = f"already_absent={want['already_absent']}"
            else:
                raise AssertionError(f"unknown expect {expect}")

        assert ok_files, f"{(way, reason, cls, moment)}: alive={unit_alive} expect={expect} got={got}"
        assert got == want, f"{(way, reason, cls, moment)}: got={got} want={want}"
        return f"{label}" + (f" ({note})" if note else "")
    finally:
        td.cleanup()


class PruneTableTest(unittest.TestCase):
    # spec: specs/ap/archive.md#R26
    # spec: specs/ap/archive.md#R60
    def test_prune_table(self):
        for (reason, cls, moment), (expect, note) in TABLE.items():
            with self.subTest(way="owner-word", reason=reason, cls=cls, moment=moment):
                if expect == "n/a":
                    _REPORT.append(("owner-word", reason, cls, moment, f"does not apply ({note})"))
                    continue
                res = _run_case(reason, cls, moment, expect, note, way="owner-word")
                _REPORT.append(("owner-word", reason, cls, moment, res))

    # spec: specs/ap/archive.md#R26
    # spec: specs/ap/archive.md#R57
    # spec: specs/ap/archive.md#R60
    def test_prune_table_policy(self):
        for (reason, cls, moment), (expect, note) in TABLE.items():
            with self.subTest(way="policy", reason=reason, cls=cls, moment=moment):
                if expect == "n/a":
                    _REPORT.append(("policy", reason, cls, moment, f"does not apply ({note})"))
                    continue
                p_exp, p_note = _policy_expect(reason, cls, moment, expect, note)
                res = _run_case(reason, cls, moment, p_exp, p_note, way="policy")
                _REPORT.append(("policy", reason, cls, moment, res))

    # spec: specs/ap/archive.md#R59
    # spec: specs/ap/archive.md#R60
    def test_judge_table(self):
        for (reason, cls, moment), (expect, note) in TABLE.items():
            if moment not in ("m1", "m4"):
                continue
            with self.subTest(way="judge", reason=reason, cls=cls, moment=moment):
                if expect == "n/a":
                    _REPORT.append(("judge", reason, cls, moment, f"does not apply ({note})"))
                    continue
                p_exp, p_note = _policy_expect(reason, cls, moment, expect, note)
                res = _run_case(reason, cls, moment, p_exp, p_note, way="judge")
                _REPORT.append(("judge", reason, cls, moment, res))

    # spec: specs/ap/archive.md#R5
    def test_upload_only_classes_refused(self):
        ap = keeps._load_ap_archive()
        upload_only = sorted(k for k, v in ap.CLASSES.items() if v.get("upload_only"))
        self.assertEqual(set(ap.CLASSES) - set(upload_only), set(CLASSES))
        for cls in upload_only:
            with self.subTest(cls=cls):
                td = tempfile.TemporaryDirectory(prefix="ap-table-uo-")
                try:
                    e = ArchiveEnv(td.name)
                    rid = f"{cls}-older-7d-20261211T140000Z-00000000"
                    write_file(os.path.join(e.state, "log.jsonl"), json.dumps({
                        "id": rid, "class": cls, "state": "restorable",
                    }) + "\n", mode=0o600)
                    with mock.patch.dict(os.environ, e.base_env(), clear=True):
                        with self.assertRaises(ap.Stop) as ctx:
                            ap.do_prune(rid, {"--owner-word": "w", "--client": "c",
                                              "--agent": "a", "--session": "s"})
                    self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (2, "upload_only_class"))
                    _REPORT.append(("owner-word", "upload_only_class", cls, "m1", "refused upload_only_class (exit 2)"))
                finally:
                    td.cleanup()


def _print_report():
    if not VERBOSE:
        return
    print("\n=== ap-archive prune table (way x reason x class x moment: result) ===")
    for way, reason, cls, moment, res in _REPORT:
        print(f"{way:<11} {reason:<26} {cls:<16} {moment}  {res}")
    known = [(w, r, c, m, res) for w, r, c, m, res in _REPORT if "KNOWN:" in res]
    print(f"=== total={len(_REPORT)} known={len(known)} ===")


if __name__ == "__main__":
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(PruneTableTest)
    runner = unittest.TextTestRunner(verbosity=2 if VERBOSE else 1)
    result = runner.run(suite)
    _print_report()
    sys.exit(0 if result.wasSuccessful() else 1)
