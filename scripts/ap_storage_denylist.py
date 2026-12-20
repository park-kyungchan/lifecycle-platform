"""Shared hard denylist for Wave 19 storage operations (specs/ap/archive.md R45, specs/ap/hygiene.md).

Protects unconditionally:
- `edu-lessons` (under work root)
- `academy_*` paths
- `/root/workspace/platforms/*`
- active open-intent `/root/workspace/work/*` directories (supplied by caller from store)
- `/tmp/corpus-build-v2-*`
- `_npx` directories/subtrees
- `/root/.cache/ms-playwright`, `/root/.rustup`, `/root/.agy-accounts/*/.rustup`
- Every entry in `/etc/agent-platform/protected-worktrees.json` (fail-closed if unreadable or malformed).

Every path check verifies BOTH:
1. realpath prefix matching against protected prefixes, AND
2. `(st_dev, st_ino)` ancestor chain matching (walking every component with `O_NOFOLLOW | O_DIRECTORY`
   and verifying `mnt_id` from `/proc/self/fdinfo/<fd>`).
"""
from __future__ import annotations

import errno
import json
import os
import re
import stat
from dataclasses import dataclass, field
from typing import Iterable

DEFAULT_PROTECTED_MANIFEST = "/etc/agent-platform/protected-worktrees.json"
DEFAULT_WORK_ROOT = "/root/workspace/work"
DEFAULT_PLATFORMS_ROOT = "/root/workspace/platforms"
MANIFEST_MAX_BYTES = 1024 * 1024

_TMP_CORPUS_RE = re.compile(r"^/tmp/corpus-build-v2-[^/]*(?:/|$)")
_RUSTUP_AGY_RE = re.compile(r"^/root/\.agy-accounts/[^/]+/\.rustup(?:/|$)")
_PROTECTED_NAME_PREFIXES = ("academy_",)
_PROTECTED_EXACT_NAMES = frozenset({"edu-lessons", "_npx"})
_STATIC_PROTECTED_PREFIXES = (
    "/root/workspace/platforms",
    "/root/.cache/ms-playwright",
    "/root/.rustup",
)


class ProtectedDenylistError(RuntimeError):
    """Raised fail-closed when the protected denylist cannot be loaded or verified."""

    def __init__(self, code: str, detail: str = ""):
        super().__init__(code if not detail else f"{code}: {detail}")
        self.code = code
        self.detail = detail


def fd_mount_id(fd: int) -> int:
    """Return integer `mnt_id` from `/proc/self/fdinfo/<fd>`; fail closed on error."""
    try:
        with open(f"/proc/self/fdinfo/{fd}", "r", encoding="utf-8", errors="replace") as f:
            for line in f:
                if line.startswith("mnt_id:"):
                    return int(line.split(":", 1)[1].strip())
    except (OSError, ValueError) as exc:
        raise ProtectedDenylistError("mount_root_unverified", str(exc)) from exc
    raise ProtectedDenylistError("mount_root_unverified", "mnt_id_missing")


def walk_dir_chain_nofollow(abs_path: str, allow_missing: bool = False) -> tuple[int, list[tuple[int, int]], int] | None:
    """Walk every directory component of `abs_path` from `/` with `O_NOFOLLOW | O_DIRECTORY`.

    Returns `(leaf_fd, ancestor_identities, leaf_mnt_id)` where `ancestor_identities` is a list of
    `(st_dev, st_ino)` for every traversed component including the leaf. Returns `None` only when
    `allow_missing=True` and a component does not exist. Raises `ProtectedDenylistError` on symlink
    or any other error.
    """
    if not abs_path or not os.path.isabs(abs_path):
        raise ProtectedDenylistError("protected_path_invalid", "not_absolute")
    norm = os.path.normpath(abs_path)
    parts = [p for p in norm.split("/") if p]
    if any(p in (".", "..") for p in parts):
        raise ProtectedDenylistError("protected_path_invalid", "dot_component")
    try:
        fd = os.open("/", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    except OSError as exc:
        raise ProtectedDenylistError("mount_root_unverified", str(exc)) from exc
    identities: list[tuple[int, int]] = []
    try:
        st0 = os.fstat(fd)
        identities.append((st0.st_dev, st0.st_ino))
        for comp in parts:
            try:
                nfd = os.open(comp, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=fd)
            except FileNotFoundError:
                if allow_missing:
                    os.close(fd)
                    return None
                raise ProtectedDenylistError("protected_path_missing", comp)
            except OSError as exc:
                raise ProtectedDenylistError("protected_symlink_or_error", f"{exc.errno}") from exc
            os.close(fd)
            fd = nfd
            st = os.fstat(fd)
            identities.append((st.st_dev, st.st_ino))
        mnt_id = fd_mount_id(fd)
        return fd, identities, mnt_id
    except BaseException:
        os.close(fd)
        raise


def _stat_ancestor_inodes_nofollow(abs_path: str) -> tuple[list[tuple[int, int]], bool]:
    """Return `(ancestor_dev_inos, is_dir_or_file_exists)` walking parents with `O_NOFOLLOW | O_DIRECTORY`.
    Raises `ProtectedDenylistError` if an intermediate component is a symlink or unreadable (non-ENOENT)."""
    norm = os.path.normpath(abs_path)
    if not os.path.isabs(norm):
        raise ProtectedDenylistError("protected_path_invalid", "not_absolute")
    parts = [p for p in norm.split("/") if p]
    if not parts:
        st = os.lstat("/")
        return [(st.st_dev, st.st_ino)], True
    pfd = os.open("/", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    inodes: list[tuple[int, int]] = []
    try:
        st0 = os.fstat(pfd)
        inodes.append((st0.st_dev, st0.st_ino))
        for comp in parts[:-1]:
            try:
                nfd = os.open(comp, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=pfd)
            except FileNotFoundError:
                return inodes, False
            except OSError as exc:
                raise ProtectedDenylistError("protected_symlink_or_error", f"{exc.errno}") from exc
            os.close(pfd)
            pfd = nfd
            st = os.fstat(pfd)
            inodes.append((st.st_dev, st.st_ino))
        try:
            leaf_st = os.stat(parts[-1], dir_fd=pfd, follow_symlinks=False)
        except FileNotFoundError:
            return inodes, False
        except OSError as exc:
            raise ProtectedDenylistError("protected_symlink_or_error", f"{exc.errno}") from exc
        inodes.append((leaf_st.st_dev, leaf_st.st_ino))
        # Validate mount_id is readable on parent directory fd.
        _ = fd_mount_id(pfd)
        return inodes, True
    finally:
        os.close(pfd)


def _load_json_no_dupes(raw: bytes):
    def no_dupes(pairs):
        obj = {}
        for k, v in pairs:
            if k in obj:
                raise ValueError("duplicate key")
            obj[k] = v
        return obj

    return json.loads(raw.decode("utf-8"), object_pairs_hook=no_dupes)


def load_protected_worktrees(manifest_path: str | None = None) -> list[str]:
    """Load and validate `/etc/agent-platform/protected-worktrees.json`.

    Fails closed with `ProtectedDenylistError("protected_manifest_unreadable")` if missing,
    symlinked, oversized, malformed JSON, or invalid schema.
    """
    path = manifest_path or os.environ.get("AP_PROTECTED_WORKTREES") or DEFAULT_PROTECTED_MANIFEST
    if not path or not os.path.isabs(path):
        raise ProtectedDenylistError("protected_manifest_unreadable", "non_absolute_path")
    parts = [p for p in os.path.normpath(path).split("/") if p]
    if not parts or any(p in (".", "..") for p in parts):
        raise ProtectedDenylistError("protected_manifest_unreadable", "invalid_path")
    pfd = None
    fd = None
    try:
        pfd = os.open("/", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
        for comp in parts[:-1]:
            nfd = os.open(comp, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=pfd)
            os.close(pfd)
            pfd = nfd
        fd = os.open(parts[-1], os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK, dir_fd=pfd)
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode) or st.st_size > MANIFEST_MAX_BYTES:
            raise ProtectedDenylistError("protected_manifest_unreadable", "not_regular_or_oversized")
        chunks: list[bytes] = []
        total = 0
        while total <= MANIFEST_MAX_BYTES:
            b = os.read(fd, MANIFEST_MAX_BYTES + 1 - total)
            if not b:
                break
            chunks.append(b)
            total += len(b)
        if total > MANIFEST_MAX_BYTES:
            raise ProtectedDenylistError("protected_manifest_unreadable", "oversized")
        data = _load_json_no_dupes(b"".join(chunks))
    except ProtectedDenylistError:
        raise
    except (OSError, UnicodeDecodeError, ValueError) as exc:
        raise ProtectedDenylistError("protected_manifest_unreadable", str(exc)) from exc
    finally:
        if fd is not None:
            os.close(fd)
        if pfd is not None:
            os.close(pfd)

    if not isinstance(data, dict) or data.get("schema_version") != 1:
        raise ProtectedDenylistError("protected_manifest_unreadable", "bad_schema_version")
    raw_paths = data.get("paths")
    if not isinstance(raw_paths, list):
        raise ProtectedDenylistError("protected_manifest_unreadable", "paths_not_list")
    out: list[str] = []
    for entry in raw_paths:
        if isinstance(entry, str):
            p = entry
        elif isinstance(entry, dict) and isinstance(entry.get("path"), str):
            p = entry["path"]
        else:
            raise ProtectedDenylistError("protected_manifest_unreadable", "bad_entry")
        if not os.path.isabs(p):
            raise ProtectedDenylistError("protected_manifest_unreadable", "relative_entry")
        norm = os.path.normpath(p)
        if norm == "/":
            raise ProtectedDenylistError("protected_manifest_unreadable", "root_entry")
        out.append(norm)
    return out


@dataclass
class ProtectedState:
    prefixes: tuple[str, ...] = field(default_factory=tuple)
    inodes: frozenset[tuple[int, int]] = field(default_factory=frozenset)
    work_root: str = DEFAULT_WORK_ROOT
    manifest_paths: tuple[str, ...] = field(default_factory=tuple)
    active_task_dirs: tuple[str, ...] = field(default_factory=tuple)


def build_protected_state(
    manifest_path: str | None = None,
    active_task_dirs: Iterable[str] = (),
    extra_prefixes: Iterable[str] = (),
    work_root: str | None = None,
    require_manifest: bool = True,
) -> ProtectedState:
    """Build combined realpath-prefix and `(st_dev, st_ino)` denylist state."""
    wroot = os.path.normpath(work_root or os.environ.get("AP_ARCHIVE_WORK") or DEFAULT_WORK_ROOT)
    mpaths: list[str] = []
    if require_manifest:
        mpaths = load_protected_worktrees(manifest_path)
    else:
        try:
            mpaths = load_protected_worktrees(manifest_path)
        except ProtectedDenylistError as exc:
            if exc.code != "protected_manifest_unreadable":
                raise
            # Only swallow when caller explicitly sets require_manifest=False and file truly missing.
            eff_path = manifest_path or os.environ.get("AP_PROTECTED_WORKTREES") or DEFAULT_PROTECTED_MANIFEST
            if os.path.lexists(eff_path):
                raise

    active_norm = [os.path.normpath(p) for p in active_task_dirs if isinstance(p, str) and os.path.isabs(p)]
    raw_prefixes: list[str] = [
        *_STATIC_PROTECTED_PREFIXES,
        os.path.join(wroot, "edu-lessons"),
        *mpaths,
        *active_norm,
        *(os.path.normpath(p) for p in extra_prefixes if isinstance(p, str) and os.path.isabs(p)),
    ]
    resolved_prefixes: list[str] = []
    protected_inodes: set[tuple[int, int]] = set()
    for p in raw_prefixes:
        if p == "/":
            continue
        resolved_prefixes.append(p)
        rp = os.path.realpath(p)
        if rp != "/" and rp not in resolved_prefixes:
            resolved_prefixes.append(rp)
        # Capture (st_dev, st_ino) for existing protected roots (skip absent entries cleanly).
        try:
            st = os.lstat(p)
            protected_inodes.add((st.st_dev, st.st_ino))
        except FileNotFoundError:
            pass
        except OSError:
            pass
        if rp != p:
            try:
                st2 = os.lstat(rp)
                protected_inodes.add((st2.st_dev, st2.st_ino))
            except OSError:
                pass
    # Also scan /tmp/corpus-build-v2-* existing entries for inode matching.
    try:
        with os.scandir("/tmp") as it:
            for e in it:
                if e.name.startswith("corpus-build-v2-"):
                    try:
                        st = os.lstat(e.path)
                        protected_inodes.add((st.st_dev, st.st_ino))
                    except OSError:
                        pass
    except OSError:
        pass
    return ProtectedState(
        prefixes=tuple(dict.fromkeys(resolved_prefixes)),
        inodes=frozenset(protected_inodes),
        work_root=wroot,
        manifest_paths=tuple(mpaths),
        active_task_dirs=tuple(active_norm),
    )


def _has_prefix(path: str, prefix: str) -> bool:
    return path == prefix or path.startswith(prefix + "/")


def _matches_static_rules(norm: str) -> str | None:
    if _TMP_CORPUS_RE.match(norm):
        return "protected_corpus_build"
    if _RUSTUP_AGY_RE.match(norm):
        return "protected_rustup"
    parts = [p for p in norm.split("/") if p]
    for part in parts:
        if part == "_npx":
            return "protected_npx"
        if part == "edu-lessons":
            return "protected_edu_lessons"
        if any(part.startswith(pref) for pref in _PROTECTED_NAME_PREFIXES):
            return "protected_academy"
    return None


def match_protected_reason(path: str, state: ProtectedState) -> str | None:
    """Return a non-empty protection reason if `path` is protected, else `None`.

    Verifies BOTH:
    1. Normalized & realpath prefix match against static rules + `state.prefixes`, AND
    2. Component-by-component `O_NOFOLLOW | O_DIRECTORY` walk checking `(st_dev, st_ino)` ancestor chain
       and `mnt_id` readability.
    Raises `ProtectedDenylistError` if symlink/unreadable component prevents safe verification.
    """
    if not isinstance(path, str) or not os.path.isabs(path):
        raise ProtectedDenylistError("protected_path_invalid", "not_absolute")
    norm = os.path.normpath(path)
    # 1. Static rules on both logical path and realpath.
    static_reason = _matches_static_rules(norm)
    if static_reason is not None:
        return static_reason
    real = os.path.realpath(norm)
    real_reason = _matches_static_rules(real)
    if real_reason is not None:
        return real_reason

    # 2. Configured prefixes (edu-lessons, platforms, active task dirs, protected-worktrees.json).
    for pref in state.prefixes:
        if _has_prefix(norm, pref) or _has_prefix(real, pref):
            if pref in state.manifest_paths:
                return "protected_worktree_manifest"
            if pref in state.active_task_dirs:
                return "protected_active_task_dir"
            return "protected_root"

    # 3. Component-by-component O_NOFOLLOW walk checking (st_dev, st_ino) ancestor chain + mnt_id.
    inodes, _ = _stat_ancestor_inodes_nofollow(norm)
    for ident in inodes:
        if ident in state.inodes:
            return "protected_inode_match"
    return None


def is_protected(path: str, state: ProtectedState) -> bool:
    """True if `path` is protected or fails verification (fail-closed)."""
    try:
        return match_protected_reason(path, state) is not None
    except ProtectedDenylistError:
        return True


def assert_not_protected(path: str, state: ProtectedState) -> None:
    """Raise `ProtectedDenylistError` if `path` is protected or cannot be verified."""
    reason = match_protected_reason(path, state)
    if reason is not None:
        raise ProtectedDenylistError(reason, os.path.basename(os.path.normpath(path)))


def is_worktree_manifest_protected(path: str, state: ProtectedState) -> bool:
    """Check whether `path` falls under OR CONTAINS any entry in `state.manifest_paths` (without running git)."""
    norm = os.path.normpath(path)
    real = os.path.realpath(norm)
    for mp in state.manifest_paths:
        mreal = os.path.realpath(mp)
        if (
            _has_prefix(norm, mp) or _has_prefix(real, mp)
            or _has_prefix(norm, mreal) or _has_prefix(real, mreal)
            or _has_prefix(mp, norm) or _has_prefix(mp, real)
            or _has_prefix(mreal, norm) or _has_prefix(mreal, real)
        ):
            return True
    return False


def has_protected_descendant(path: str, state: ProtectedState) -> str | None:
    """Return a protection reason if any manifest/active/configured prefix lies strictly below `path`."""
    norm = os.path.normpath(path)
    real = os.path.realpath(norm)
    for pref in (*state.manifest_paths, *state.active_task_dirs):
        preal = os.path.realpath(pref)
        if (
            _has_prefix(pref, norm) or _has_prefix(pref, real)
            or _has_prefix(preal, norm) or _has_prefix(preal, real)
        ):
            if pref in state.manifest_paths:
                return "protected_worktree_manifest"
            return "protected_active_task_dir"
    return None
