//! `backup` and `backup retire-stale-v2`: verified copies of each domain's file,
//! OS-clock-gated academy retention with in-process locked Tier-1 verification and
//! `(dev, ino, sha256)` pinning, plus 4-phase POSIX/SQLite retirement of stale
//! `academy_{memory,read}.sqlite*` under `ont/v2` (`specs/ont/read-sql.md` R30, R31).
use crate::refusal::io;
use crate::{Answer, Context, Failure, Refusal, sha256_hex};
use ont_core::schema::{Schema, SchemaPin};
use ont_sql::StoreBackend;
use ont_sql::rusqlite::{Connection, OpenFlags, types::ValueRef};
use rustix::fs::{
    AtFlags, CWD, Dir, FileType, FlockOperation, Mode, OFlags, RenameFlags, fcntl_lock, flock,
    fstat, fsync, mkdirat, openat, renameat_with, stat, statat, unlinkat,
};
use rustix::io::Errno;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct BackupRequest {}

/// CLI options for `ont backup retire-stale-v2`.
#[derive(Debug, Clone, Default)]
pub struct RetireArgs {
    pub v2_dir: Option<PathBuf>,
    pub academy_dir: Option<PathBuf>,
    pub shim: Option<PathBuf>,
    pub tier2_dir: Option<PathBuf>,
}

const KEEP: usize = 3;

/// Real OS wall-clock gate (`2026-12-21T06:57:00Z`, epoch 1797836220) before which
/// neither local pruning on `academy*` stores nor `retire-stale-v2` may delete files.
/// Never reads `ctx.now` or `--now`.
pub const ACADEMY_PRUNE_GATE_EPOCH: u64 = 1_797_836_220;

const DEFAULT_V2_DIR: &str = "/var/lib/ontology-platform/ont/v2";
const DEFAULT_ACADEMY_DIR: &str = "/var/lib/ontology-platform/academy";
const DEFAULT_SHIM_PATH: &str = "/usr/local/bin/edu-academy-memory";
const ACADEMY_DOMAINS: [&str; 2] = ["academy_memory", "academy_read"];
const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];
const QUARANTINE_PREFIX: &str = ".retire-quarantine-";
const COMMITTED_NAME: &str = "COMMITTED";

/// Real OS wall-clock seconds from `SystemTime::now()` (never `ctx.now` / `--now`).
fn os_now_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Back up an existing SQL store directory (`ont-sql`), keeping the newest
/// three copies per domain. No principal is bound: a backup needs no grant.
pub fn backup(ctx: &Context, _req: &BackupRequest) -> Result<Answer, Failure> {
    crate::sql::backup(ctx, &ctx.store)
}

/// `(YYYYMMDDTHHMMSSZ, n)` of a name `ontology-<stamp>(-<n>)?.sqlite` as this
/// command writes it; the first backup of a second has n = 1.
#[cfg(test)]
fn parse_name(name: &str) -> Option<(String, u32)> {
    parse_prefixed("ontology", name)
}

/// `parse_name` of a name `<prefix>-<stamp>(-<n>)?.sqlite`.
fn parse_prefixed(prefix: &str, name: &str) -> Option<(String, u32)> {
    let mid = name
        .strip_prefix(prefix)?
        .strip_prefix('-')?
        .strip_suffix(".sqlite")?;
    let (stamp, suffix) = match mid.split_once('-') {
        Some((s, n)) => (s, Some(n)),
        None => (mid, None),
    };
    let b = stamp.as_bytes();
    let ok = b.len() == 16
        && b[..8].iter().all(u8::is_ascii_digit)
        && b[8] == b'T'
        && b[9..15].iter().all(u8::is_ascii_digit)
        && b[15] == b'Z';
    if !ok {
        return None;
    }
    let n = match suffix {
        None => 1,
        Some(s) if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) => s.parse().ok()?,
        Some(_) => return None,
    };
    Some((stamp.to_string(), n))
}

fn utc_stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let tod = secs % 86_400;
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        tod / 3600,
        (tod / 60) % 60,
        tod % 60
    )
}

fn set_mode(path: &Path, mode: u32) -> Result<(), Failure> {
    io!(
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)),
        "mode_change_failed"
    );
    Ok(())
}

/// The backup directory: created with mode 0700 (`DirBuilder`, so there is
/// no wider moment); an existing directory must be a real directory and is
/// narrowed to 0700 when wider.
pub(crate) fn backup_dir(dir: PathBuf) -> Result<PathBuf, Failure> {
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) => {
            if !meta.is_dir() {
                return Err(Failure::Internal(crate::internal!("backup_dir_invalid")));
            }
            if meta.permissions().mode() & 0o077 != 0 {
                set_mode(&dir, 0o700)?;
            }
        }
        Err(_) => {
            io!(
                std::fs::DirBuilder::new().mode(0o700).create(&dir),
                "backup_dir_create_failed"
            );
        }
    }
    Ok(dir)
}

/// A retention failure as `retention_failure` names it.
fn failure_text(failure: Failure) -> String {
    match failure {
        Failure::Internal(i) => format!("{}@{}:{}", i.code, i.file, i.line),
        Failure::Refused(r) => r.code.to_string(),
    }
}

thread_local! {
    static BEFORE_PUBLISH: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    static RETIRE_FAULT: std::cell::RefCell<Option<RetireFault>> = const { std::cell::RefCell::new(None) };
}

/// Test seam: run once on this thread, after the publication of a backup on
/// the second store core finds its first free name and before it links it.
#[doc(hidden)]
pub fn __set_before_publish_hook(hook: impl FnOnce() + 'static) {
    BEFORE_PUBLISH.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

type Phase3Hook = Box<dyn FnOnce(&Path)>;
type RowHash = [u8; 32];
type CanonicalRows = (Vec<RowHash>, BTreeMap<RowHash, usize>);

/// Test seam: deterministic syscall/crash fault injection for `retire-stale-v2`
/// integration tests (never reachable from CLI arguments or environment).
#[doc(hidden)]
pub enum RetireFault {
    Phase2RenameFailAfter(usize),
    RecoveryReverseRenameFailAfter { after: usize, errno: i32 },
    Phase3BeforeReverify(Phase3Hook),
    Phase4UnlinkFailAfter(usize),
}

#[doc(hidden)]
pub fn __set_retire_fault_hook(fault: Option<RetireFault>) {
    RETIRE_FAULT.with(|slot| *slot.borrow_mut() = fault);
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FilePin {
    name: String,
    dev: u64,
    ino: u64,
    sha256: String,
}

fn open_dir_nofollow(path: &Path) -> Result<OwnedFd, Errno> {
    openat(
        CWD,
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
}

fn open_lock_ex_nb(dirfd: &OwnedFd, name: &str) -> Result<OwnedFd, Failure> {
    let fd = match openat(
        dirfd,
        name,
        OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    ) {
        Ok(fd) => fd,
        Err(Errno::LOOP) => return Err(Refusal::new("store_path_is_symlink").into()),
        Err(_) => return Err(Failure::Internal(crate::internal!("backup_lock_failed"))),
    };
    let st = fstat(&fd).map_err(|_| Failure::Internal(crate::internal!("backup_lock_failed")))?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(Failure::Internal(crate::internal!("backup_lock_failed")));
    }
    match flock(&fd, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(fd),
        Err(Errno::WOULDBLOCK) => Err(Refusal::new("store_busy").into()),
        Err(_) => Err(Failure::Internal(crate::internal!("backup_lock_failed"))),
    }
}

fn pin_file_in_dir(
    dirfd: &OwnedFd,
    name: &str,
    require_nlink_one: bool,
) -> Result<FilePin, Failure> {
    let st_pre = match statat(dirfd, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(s) => s,
        Err(_) => return Err(Failure::Internal(crate::internal!("backup_read_failed"))),
    };
    let ft = FileType::from_raw_mode(st_pre.st_mode);
    if ft == FileType::Symlink {
        return Err(Refusal::new("store_path_is_symlink").into());
    }
    if ft != FileType::RegularFile {
        return Err(Failure::Internal(crate::internal!("backup_read_failed")));
    }
    if require_nlink_one && st_pre.st_nlink != 1 {
        return Err(Refusal::new("store_path_is_hardlinked").into());
    }
    let fd = match openat(
        dirfd,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::LOOP) => return Err(Refusal::new("store_path_is_symlink").into()),
        Err(_) => return Err(Failure::Internal(crate::internal!("backup_read_failed"))),
    };
    let st = fstat(&fd).map_err(|_| Failure::Internal(crate::internal!("backup_read_failed")))?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(Failure::Internal(crate::internal!("backup_read_failed")));
    }
    if require_nlink_one && st.st_nlink != 1 {
        return Err(Refusal::new("store_path_is_hardlinked").into());
    }
    if st.st_dev != st_pre.st_dev || st.st_ino != st_pre.st_ino {
        return Err(Refusal::new("backup_pin_race").into());
    }
    let mut file = std::fs::File::from(fd);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|_| Failure::Internal(crate::internal!("backup_read_failed")))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let sha256 = hex_lower(&hasher.finalize());
    Ok(FilePin {
        name: name.to_string(),
        dev: st.st_dev,
        ino: st.st_ino,
        sha256,
    })
}

fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn list_dir_names(dirfd: &OwnedFd) -> Result<Vec<String>, Errno> {
    let dup = openat(
        dirfd,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let dir = Dir::new(dup)?;
    let mut names = Vec::new();
    for entry in dir {
        let entry = entry?;
        let raw = entry.file_name().to_bytes();
        if raw == b"." || raw == b".." {
            continue;
        }
        if let Ok(name) = std::str::from_utf8(raw) {
            names.push(name.to_string());
        }
    }
    names.sort();
    Ok(names)
}

/// A private directory `.tmp-<pid>-<k>` of mode 0700 in `dir`, k from 1.
fn private_dir(dir: &Path) -> Result<PathBuf, Failure> {
    let pid = std::process::id();
    let mut k: u32 = 1;
    loop {
        let path = dir.join(format!(".tmp-{pid}-{k}"));
        match std::fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                k = k
                    .checked_add(1)
                    .ok_or(Failure::Internal(crate::internal!("backup_private_failed")))?;
            }
            Err(_) => return Err(Failure::Internal(crate::internal!("backup_private_failed"))),
        }
    }
}

/// A name is taken when it or its `-wal`, `-shm` or `-journal` exists, of
/// any kind; nothing there is read or followed.
fn taken(path: &Path) -> bool {
    std::iter::once(String::new())
        .chain(SIDECARS.map(String::from))
        .any(|suffix| {
            let mut name = path.as_os_str().to_os_string();
            name.push(suffix);
            std::fs::symlink_metadata(PathBuf::from(name)).is_ok()
        })
}

/// One verified copy of each domain's file in the private directory (R30):
/// `VACUUM INTO <private>/<domain>.sqlite`, mode 0600, `verify_copy` (WAL + pin),
/// `verify_copy_readonly` (`st_nlink == 1` + `PRAGMA integrity_check == "ok"` + pin),
/// then the sha256 of the bytes.
fn copy_domains<'a>(
    store: &'a crate::backend::Store,
    private: &Path,
) -> Result<Vec<(&'a str, PathBuf, String, SchemaPin)>, Failure> {
    let mut copies = Vec::new();
    for domain in store.domains() {
        let pin = store
            .schema_set()
            .pin(domain)
            .cloned()
            .ok_or(Failure::Internal(crate::internal!("backup_pin_missing")))?;
        let target = private.join(format!("{domain}.sqlite"));
        if let Err(e) = store.backup_to(domain, &target) {
            return Err(crate::sql::sql_err(e));
        }
        set_mode(&target, 0o600)?;
        if let Err(e) = ont_sql::verify_copy(&target, &pin) {
            return Err(crate::sql::sql_err(e));
        }
        if let Err(e) = ont_sql::verify_copy_readonly(&target, &pin) {
            return Err(crate::sql::sql_err(e));
        }
        let bytes = io!(std::fs::read(&target), "backup_read_failed");
        copies.push((domain, target, sha256_hex(&bytes), pin));
    }
    Ok(copies)
}

/// Publish each copy by a hard link under the first free name
/// `<domain>-<stamp>.sqlite`, else `-<n>` from 2; a name another call made
/// meanwhile takes the next n. Every name linked is pushed to `linked`.
fn publish(
    copies: &[(&str, PathBuf, String, SchemaPin)],
    dir: &Path,
    stamp: &str,
    linked: &mut Vec<PathBuf>,
) -> Result<(), Failure> {
    for (domain, source, _, _) in copies {
        let mut n: u32 = 1;
        loop {
            let name = if n == 1 {
                format!("{domain}-{stamp}.sqlite")
            } else {
                format!("{domain}-{stamp}-{n}.sqlite")
            };
            let target = dir.join(name);
            if !taken(&target) {
                let hook = BEFORE_PUBLISH.with(|slot| slot.borrow_mut().take());
                if let Some(hook) = hook {
                    hook();
                }
                match std::fs::hard_link(source, &target) {
                    Ok(()) => {
                        linked.push(target);
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(_) => {
                        return Err(Failure::Internal(crate::internal!("backup_publish_failed")));
                    }
                }
            }
            n = n
                .checked_add(1)
                .ok_or(Failure::Internal(crate::internal!("backup_publish_failed")))?;
        }
    }
    Ok(())
}

/// The copies of `backup` with `--sql-store DIR` (R30, R31) under the
/// store's canonical directory. Always reads real OS `SystemTime::now()` for
/// the academy prune gate (never `ctx.now` / `--now`).
pub(crate) fn take_domains(
    store: &crate::backend::Store,
    dir: &Path,
    now: u64,
    no_prune: bool,
) -> Result<(Vec<Value>, Option<String>), Failure> {
    take_domains_inner(store, dir, now, no_prune, os_now_seconds())
}

/// Test seam for deterministic OS-clock testing of `take_domains`.
#[doc(hidden)]
pub fn __take_domains_with_os_now(
    store_dir: &Path,
    now: u64,
    no_prune: bool,
    os_now: u64,
) -> Result<(Vec<Value>, Option<String>), Failure> {
    let store = crate::sql::open(store_dir)?;
    store.files_only()?;
    take_domains_inner(&store, store_dir, now, no_prune, os_now)
}

fn take_domains_inner(
    store: &crate::backend::Store,
    dir: &Path,
    now: u64,
    no_prune: bool,
    os_now: u64,
) -> Result<(Vec<Value>, Option<String>), Failure> {
    let store_dirfd = open_dir_nofollow(store.dir())
        .map_err(|_| Failure::Internal(crate::internal!("backup_dir_invalid")))?;
    let _backup_lock = open_lock_ex_nb(&store_dirfd, ".backup.lock")?;

    let answer_dir = dir.join("backup");
    let backup = backup_dir(store.dir().join("backup"))?;
    let stamp = utc_stamp(now);
    let private = private_dir(&backup)?;
    let mut linked = Vec::new();
    let made = copy_domains(store, &private)
        .and_then(|copies| publish(&copies, &backup, &stamp, &mut linked).map(|()| copies));
    let _ = std::fs::remove_dir_all(&private);
    let copies = match made {
        Ok(copies) => copies,
        Err(e) => {
            for path in &linked {
                let _ = std::fs::remove_file(path);
            }
            return Err(e);
        }
    };

    // In-process Tier-1 verification on the published copies (now st_nlink == 1)
    // and (dev, ino, sha256) pinning under the exclusive backup lock.
    let backup_dirfd = open_dir_nofollow(&backup)
        .map_err(|_| Failure::Internal(crate::internal!("backup_dir_invalid")))?;
    let mut verified_pins = Vec::with_capacity(copies.len());
    for ((_, _, expected_sha, pin), path) in copies.iter().zip(&linked) {
        if let Err(e) = ont_sql::verify_copy_readonly(path, pin) {
            return Err(crate::sql::sql_err(e));
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(Failure::Internal(crate::internal!("backup_read_failed")))?;
        let fpin = pin_file_in_dir(&backup_dirfd, name, true)?;
        if fpin.sha256 != *expected_sha {
            return Err(Failure::Internal(crate::internal!(
                "backup_verify_mismatch"
            )));
        }
        verified_pins.push(fpin);
    }

    let has_academy = store.domains().iter().any(|d| d.starts_with("academy"));
    let prune_blocked = no_prune || (has_academy && os_now < ACADEMY_PRUNE_GATE_EPOCH);

    let mut retention_failure = None;
    if !prune_blocked {
        for ((domain, _, _, _), snap_pin) in copies.iter().zip(&verified_pins) {
            if let Err(e) = retain_pinned(&backup_dirfd, domain, snap_pin, &verified_pins)
                && retention_failure.is_none()
            {
                retention_failure = Some(failure_text(e));
            }
        }
    }

    let files = copies
        .iter()
        .zip(&linked)
        .map(|((domain, _, sha256, _), path)| {
            let name = path.file_name().map(PathBuf::from).unwrap_or_default();
            json!({
                "domain":domain,
                "path":answer_dir.join(name).display().to_string(),
                "sha256":sha256
            })
        })
        .collect();
    Ok((files, retention_failure))
}

/// Keep the newest `KEEP` backups by `(name timestamp, suffix)`:
/// - pins `(dev, ino, sha256)` of candidate old files
/// - re-verifies the published verified snapshot's `(dev, ino, st_nlink == 1)`
/// - re-stats candidate `(dev, ino)` immediately before `unlinkat`
/// - never removes `snap_pin` or any verified snapshot inode.
fn retain_pinned(
    backup_dirfd: &OwnedFd,
    prefix: &str,
    snap_pin: &FilePin,
    all_verified: &[FilePin],
) -> Result<(), Failure> {
    let names = list_dir_names(backup_dirfd)
        .map_err(|_| Failure::Internal(crate::internal!("backup_list_failed")))?;
    let mut found: Vec<((String, u32), String)> = Vec::new();
    for name in names {
        let Some(key) = parse_prefixed(prefix, &name) else {
            continue;
        };
        let st = statat(backup_dirfd, name.as_str(), AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| Failure::Internal(crate::internal!("backup_list_failed")))?;
        if FileType::from_raw_mode(st.st_mode) == FileType::RegularFile {
            found.push((key, name));
        }
    }
    found.sort();
    let mut excess = found.len().saturating_sub(KEEP);
    for (_, name) in &found {
        if excess == 0 {
            break;
        }
        if name == &snap_pin.name {
            continue;
        }
        // Pin candidate (dev, ino, sha256) before unlinking.
        let cand = pin_file_in_dir(backup_dirfd, name, false)
            .map_err(|_| Failure::Internal(crate::internal!("backup_remove_failed")))?;
        if all_verified
            .iter()
            .any(|v| v.dev == cand.dev && v.ino == cand.ino)
        {
            continue;
        }
        // Re-stat the verified snapshot to ensure it is still intact at its pinned (dev, ino, nlink==1).
        let snap_st = statat(
            backup_dirfd,
            snap_pin.name.as_str(),
            AtFlags::SYMLINK_NOFOLLOW,
        )
        .map_err(|_| Failure::Internal(crate::internal!("backup_remove_failed")))?;
        if FileType::from_raw_mode(snap_st.st_mode) != FileType::RegularFile
            || snap_st.st_dev != snap_pin.dev
            || snap_st.st_ino != snap_pin.ino
            || snap_st.st_nlink != 1
        {
            return Err(Failure::Internal(crate::internal!("backup_remove_failed")));
        }
        // Re-stat candidate (dev, ino) immediately before unlinkat.
        let restat = statat(backup_dirfd, name.as_str(), AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| Failure::Internal(crate::internal!("backup_remove_failed")))?;
        if FileType::from_raw_mode(restat.st_mode) != FileType::RegularFile
            || restat.st_dev != cand.dev
            || restat.st_ino != cand.ino
        {
            return Err(Failure::Internal(crate::internal!("backup_remove_failed")));
        }
        unlinkat(backup_dirfd, name.as_str(), AtFlags::empty())
            .map_err(|_| Failure::Internal(crate::internal!("backup_remove_failed")))?;
        excess -= 1;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 4-phase `ont backup retire-stale-v2`
// ---------------------------------------------------------------------------

/// CLI entry point for `ont backup retire-stale-v2`.
/// Always uses real OS `SystemTime::now()` (never `--now` or `ctx.now`).
pub(crate) fn retire_stale_v2(
    args: &RetireArgs,
    sql_store: Option<&Path>,
) -> Result<Answer, Failure> {
    retire_stale_v2_inner(args, sql_store, os_now_seconds())
}

/// Test seam for deterministic OS-clock testing of `retire-stale-v2`.
#[doc(hidden)]
pub fn __retire_stale_v2_with_os_now(
    args: &RetireArgs,
    sql_store: Option<&Path>,
    os_now: u64,
) -> Result<Answer, Failure> {
    retire_stale_v2_inner(args, sql_store, os_now)
}

/// Test seam to exercise the non-blocking `fcntl(F_SETLK, F_WRLCK)` probe directly.
#[doc(hidden)]
pub fn __probe_wrlck_file(path: &Path) -> Result<(), Failure> {
    let parent = path
        .parent()
        .ok_or_else(|| Refusal::new("stale_file_locked"))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| Refusal::new("stale_file_locked"))?;
    let dirfd = open_dir_nofollow(parent).map_err(|_| Refusal::new("stale_file_locked"))?;
    probe_wrlck_in_dir(&dirfd, name)
}

fn is_candidate_stale_name(name: &str) -> bool {
    for dom in ACADEMY_DOMAINS {
        let base = format!("{dom}.sqlite");
        if name == base {
            return true;
        }
        for suf in SIDECARS {
            if name == format!("{base}{suf}") {
                return true;
            }
        }
    }
    false
}

fn verify_shim_targets_academy(
    shim_path: &Path,
    academy_dir: &Path,
    v2_dir: &Path,
) -> Result<(), Failure> {
    let fd = match openat(
        CWD,
        shim_path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::LOOP) => {
            return Err(Refusal::new("shim_verification_failed")
                .with("reason", json!("shim_is_symlink"))
                .into());
        }
        Err(_) => {
            return Err(Refusal::new("shim_verification_failed")
                .with("reason", json!("shim_unreadable"))
                .into());
        }
    };
    let st = fstat(&fd).map_err(|_| Refusal::new("shim_verification_failed"))?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile
        || (st.st_mode & 0o111) == 0
        || st.st_size == 0
        || st.st_size > 65_536
    {
        return Err(Refusal::new("shim_verification_failed")
            .with("reason", json!("shim_mode_or_size_invalid"))
            .into());
    }
    let mut text = String::new();
    let mut file = std::fs::File::from(fd);
    if file.read_to_string(&mut text).is_err() {
        return Err(Refusal::new("shim_verification_failed")
            .with("reason", json!("shim_not_utf8"))
            .into());
    }
    let norm = |p: &Path| -> String {
        let s = p.to_string_lossy();
        let trimmed = s.trim_end_matches('/');
        if trimmed.is_empty() {
            "/".to_string()
        } else {
            trimmed.to_string()
        }
    };
    let academy_norm = norm(academy_dir);
    let v2_norm = norm(v2_dir);

    let contains_path_token = |line: &str, target: &str| -> bool {
        let mut rest = line;
        while let Some(idx) = rest.find(target) {
            let before_ok = idx == 0
                || rest.as_bytes()[idx - 1].is_ascii_whitespace()
                || matches!(rest.as_bytes()[idx - 1], b'=' | b'"' | b'\'' | b':' | b'(');
            let after_idx = idx + target.len();
            let after_ok = after_idx == rest.len()
                || rest.as_bytes()[after_idx].is_ascii_whitespace()
                || matches!(
                    rest.as_bytes()[after_idx],
                    b'/' | b'"' | b'\'' | b':' | b')' | b'}' | b';'
                );
            if before_ok && after_ok {
                return true;
            }
            rest = &rest[after_idx..];
        }
        false
    };

    let mut targets_academy = false;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if contains_path_token(line, &v2_norm) {
            return Err(Refusal::new("shim_verification_failed")
                .with("reason", json!("shim_references_v2_dir"))
                .into());
        }
        if contains_path_token(line, &academy_norm) {
            targets_academy = true;
        }
    }
    if !targets_academy {
        return Err(Refusal::new("shim_verification_failed")
            .with("reason", json!("shim_missing_academy_target"))
            .into());
    }
    Ok(())
}

fn verify_regular_nlink_one_in_dir(dirfd: &OwnedFd, name: &str) -> Result<(), Failure> {
    let st = match statat(dirfd, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(s) => s,
        Err(_) => return Err(Refusal::new("store_not_found").into()),
    };
    match FileType::from_raw_mode(st.st_mode) {
        FileType::Symlink => Err(Refusal::new("store_path_is_symlink").into()),
        FileType::RegularFile => {
            if st.st_nlink != 1 {
                Err(Refusal::new("store_path_is_hardlinked").into())
            } else {
                Ok(())
            }
        }
        _ => Err(Refusal::new("store_failure").into()),
    }
}

fn generate_uuid_v4() -> Result<String, Failure> {
    let mut b = [0u8; 16];
    let mut urandom = std::fs::File::open("/dev/urandom")
        .map_err(|_| Failure::Internal(crate::internal!("retire_uuid_failed")))?;
    urandom
        .read_exact(&mut b)
        .map_err(|_| Failure::Internal(crate::internal!("retire_uuid_failed")))?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    Ok(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    ))
}

fn take_recovery_reverse_fault(restored_so_far: usize) -> Option<Errno> {
    RETIRE_FAULT.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(RetireFault::RecoveryReverseRenameFailAfter { after, errno }) = guard.as_ref()
            && restored_so_far >= *after
        {
            let e = Errno::from_raw_os_error(*errno);
            *guard = None;
            return Some(e);
        }
        None
    })
}

fn take_phase2_rename_fault(moved_so_far: usize) -> Option<Errno> {
    RETIRE_FAULT.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(RetireFault::Phase2RenameFailAfter(after)) = guard.as_ref()
            && moved_so_far >= *after
        {
            *guard = None;
            return Some(Errno::IO);
        }
        None
    })
}

fn take_phase3_before_reverify_hook() -> Option<Phase3Hook> {
    RETIRE_FAULT.with(|slot| {
        let mut guard = slot.borrow_mut();
        if matches!(guard.as_ref(), Some(RetireFault::Phase3BeforeReverify(_)))
            && let Some(RetireFault::Phase3BeforeReverify(f)) = guard.take()
        {
            return Some(f);
        }
        None
    })
}

fn take_phase4_unlink_fault(unlinked_so_far: usize) -> Option<Errno> {
    RETIRE_FAULT.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(RetireFault::Phase4UnlinkFailAfter(after)) = guard.as_ref()
            && unlinked_so_far >= *after
        {
            *guard = None;
            return Some(Errno::IO);
        }
        None
    })
}

/// Restore files from `q_dirfd` back to `v2_dirfd` via `RENAME_NOREPLACE`.
/// On partial reverse-renameat failure (e.g., `EEXIST`/`EIO`), restored files stay
/// durably intact in `v2/` (`fsync(v2_dirfd)`), unrestored stay intact in quarantine
/// (`fsync(q_dirfd)`), 0 deletions/overwrites occur, and a split-state error is returned.
fn restore_quarantine_noreplace(
    v2_dirfd: &OwnedFd,
    q_dirfd: OwnedFd,
    q_name: &str,
    entries: &[String],
) -> Result<(), Failure> {
    let mut restored = Vec::new();
    for (idx, name) in entries.iter().enumerate() {
        let res = if let Some(injected) = take_recovery_reverse_fault(restored.len()) {
            Err(injected)
        } else {
            renameat_with(
                &q_dirfd,
                name.as_str(),
                v2_dirfd,
                name.as_str(),
                RenameFlags::NOREPLACE,
            )
        };
        if let Err(err) = res {
            // Preserve restored files in v2/ and unrestored files in quarantine:
            // zero deletions, zero overwrites, fsync both directories.
            let _ = fsync(v2_dirfd);
            let _ = fsync(&q_dirfd);
            let unrestored: Vec<&str> = entries[idx..].iter().map(String::as_str).collect();
            return Err(Refusal::new("retire_recovery_split_state")
                .with("quarantine", json!(q_name))
                .with("restored", json!(restored))
                .with("unrestored", json!(unrestored))
                .with("failed_file", json!(name))
                .with("errno", json!(err.raw_os_error()))
                .into());
        }
        restored.push(name.clone());
    }
    fsync(v2_dirfd).map_err(|_| Failure::Internal(crate::internal!("retire_fsync_failed")))?;
    drop(q_dirfd);
    unlinkat(v2_dirfd, q_name, AtFlags::REMOVEDIR)
        .map_err(|_| Failure::Internal(crate::internal!("retire_rmdir_failed")))?;
    fsync(v2_dirfd).map_err(|_| Failure::Internal(crate::internal!("retire_fsync_failed")))?;
    Ok(())
}

/// Phase 1 3-case startup recovery over every `v2/.retire-quarantine-*` directory:
/// - Case A (`COMMITTED` present): unlink data -> `fsync(q_dirfd)` -> unlink `COMMITTED`
///   -> `fsync(q_dirfd)` -> `rmdir` -> `fsync(v2_dirfd)`.
/// - Case B (empty): `rmdir` -> `fsync(v2_dirfd)`.
/// - Case C (non-empty without `COMMITTED`): 0 deletions, restore via
///   `renameat_with(..., RenameFlags::NOREPLACE)` -> `fsync(v2_dirfd)` -> `rmdir` -> `fsync(v2_dirfd)`.
fn recover_quarantines(v2_dirfd: &OwnedFd) -> Result<Vec<Value>, Failure> {
    let names = list_dir_names(v2_dirfd)
        .map_err(|_| Failure::Internal(crate::internal!("retire_list_failed")))?;
    let mut actions = Vec::new();
    for q_name in names {
        if !q_name.starts_with(QUARANTINE_PREFIX) {
            continue;
        }
        let st = statat(v2_dirfd, q_name.as_str(), AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| Failure::Internal(crate::internal!("retire_stat_failed")))?;
        if FileType::from_raw_mode(st.st_mode) != FileType::Directory {
            return Err(Refusal::new("retire_quarantine_invalid")
                .with("quarantine", json!(q_name))
                .into());
        }
        let q_dirfd = openat(
            v2_dirfd,
            q_name.as_str(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| Failure::Internal(crate::internal!("retire_open_quarantine_failed")))?;
        let entries = list_dir_names(&q_dirfd)
            .map_err(|_| Failure::Internal(crate::internal!("retire_list_failed")))?;

        if entries.is_empty() {
            // Case B: empty quarantine directory.
            drop(q_dirfd);
            unlinkat(v2_dirfd, q_name.as_str(), AtFlags::REMOVEDIR)
                .map_err(|_| Failure::Internal(crate::internal!("retire_rmdir_failed")))?;
            fsync(v2_dirfd)
                .map_err(|_| Failure::Internal(crate::internal!("retire_fsync_failed")))?;
            actions.push(json!({"quarantine": q_name, "case": "B_empty_removed"}));
        } else if entries.iter().any(|e| e == COMMITTED_NAME) {
            // Case A: COMMITTED tombstone present — finish deletion cleanly.
            let c_st = statat(&q_dirfd, COMMITTED_NAME, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|_| Failure::Internal(crate::internal!("retire_stat_failed")))?;
            if FileType::from_raw_mode(c_st.st_mode) != FileType::RegularFile {
                return Err(Refusal::new("retire_quarantine_invalid")
                    .with("quarantine", json!(q_name))
                    .into());
            }
            let mut unlinked = Vec::new();
            for name in &entries {
                if name == COMMITTED_NAME {
                    continue;
                }
                unlinkat(&q_dirfd, name.as_str(), AtFlags::empty())
                    .map_err(|_| Failure::Internal(crate::internal!("retire_unlink_failed")))?;
                unlinked.push(name.clone());
            }
            fsync(&q_dirfd)
                .map_err(|_| Failure::Internal(crate::internal!("retire_fsync_failed")))?;
            unlinkat(&q_dirfd, COMMITTED_NAME, AtFlags::empty())
                .map_err(|_| Failure::Internal(crate::internal!("retire_unlink_failed")))?;
            fsync(&q_dirfd)
                .map_err(|_| Failure::Internal(crate::internal!("retire_fsync_failed")))?;
            drop(q_dirfd);
            unlinkat(v2_dirfd, q_name.as_str(), AtFlags::REMOVEDIR)
                .map_err(|_| Failure::Internal(crate::internal!("retire_rmdir_failed")))?;
            fsync(v2_dirfd)
                .map_err(|_| Failure::Internal(crate::internal!("retire_fsync_failed")))?;
            actions.push(json!({
                "quarantine": q_name,
                "case": "A_committed_cleaned",
                "unlinked": unlinked
            }));
        } else {
            // Case C: non-empty without COMMITTED — 0 deletions, restore via RENAME_NOREPLACE.
            restore_quarantine_noreplace(v2_dirfd, q_dirfd, &q_name, &entries)?;
            actions.push(json!({
                "quarantine": q_name,
                "case": "C_restored",
                "restored": entries
            }));
        }
    }
    Ok(actions)
}

/// Scan `/proc/*/fd/*` via `stat` matching any `(st_dev, st_ino)` in `targets`.
fn scan_proc_open_fds(targets: &BTreeSet<(u64, u64)>) -> Result<Option<(u64, u64)>, Failure> {
    let proc_dir = match std::fs::read_dir("/proc") {
        Ok(d) => d,
        Err(_) => {
            return Err(Failure::Internal(crate::internal!(
                "retire_proc_scan_failed"
            )));
        }
    };
    for pid_entry in proc_dir {
        let Ok(pid_entry) = pid_entry else {
            continue;
        };
        let pid_name = pid_entry.file_name();
        let Some(pid_str) = pid_name.to_str() else {
            continue;
        };
        if pid_str.is_empty() || !pid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let fd_dir = PathBuf::from("/proc").join(pid_str).join("fd");
        let Ok(fds) = std::fs::read_dir(&fd_dir) else {
            continue;
        };
        for fd_entry in fds {
            let Ok(fd_entry) = fd_entry else {
                continue;
            };
            let fd_path = fd_entry.path();
            let Ok(st) = stat(&fd_path) else {
                continue;
            };
            let key = (st.st_dev, st.st_ino);
            if targets.contains(&key) {
                return Ok(Some(key));
            }
        }
    }
    Ok(None)
}

/// Non-blocking POSIX `fcntl(F_SETLK, F_WRLCK)` probe on a quarantined file.
fn probe_wrlck_in_dir(dirfd: &OwnedFd, name: &str) -> Result<(), Failure> {
    let fd = openat(
        dirfd,
        name,
        OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| Refusal::new("stale_file_locked"))?;
    match fcntl_lock(&fd, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {
            let _ = fcntl_lock(&fd, FlockOperation::Unlock);
            Ok(())
        }
        Err(Errno::AGAIN | Errno::ACCESS) => Err(Refusal::new("stale_file_locked").into()),
        Err(_) => Err(Refusal::new("stale_file_locked").into()),
    }
}

fn immutable_uri(path: &Path) -> String {
    use std::fmt::Write;
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file:");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            uri.push(b as char);
        } else {
            let _ = write!(uri, "%{b:02X}");
        }
    }
    uri.push_str("?immutable=1");
    uri
}

fn open_immutable_conn(path: &Path) -> Result<Connection, Failure> {
    let uri = immutable_uri(path);
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let conn = Connection::open_with_flags(&uri, flags)
        .map_err(|_| Refusal::new("retire_verify_failed"))?;
    conn.execute_batch("PRAGMA query_only=1;")
        .map_err(|_| Refusal::new("retire_verify_failed"))?;
    Ok(conn)
}

fn open_authoritative_ro_conn(path: &Path) -> Result<Connection, Failure> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let conn = Connection::open_with_flags(path, flags)
        .map_err(|_| Refusal::new("retire_verify_failed"))?;
    conn.busy_timeout(std::time::Duration::from_secs(10))
        .map_err(|_| Refusal::new("retire_verify_failed"))?;
    conn.execute_batch("PRAGMA query_only=1;")
        .map_err(|_| Refusal::new("retire_verify_failed"))?;
    let app: i64 = conn
        .query_row("PRAGMA application_id", [], |r| r.get(0))
        .map_err(|_| Refusal::new("retire_verify_failed"))?;
    let ver: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|_| Refusal::new("retire_verify_failed"))?;
    if app != ont_sql::APPLICATION_ID || ver != ont_sql::USER_VERSION {
        return Err(Refusal::new("retire_verify_failed").into());
    }
    let mut stmt = conn
        .prepare("PRAGMA integrity_check")
        .map_err(|_| Refusal::new("retire_verify_failed"))?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|_| Refusal::new("retire_verify_failed"))?;
    let mut checks = Vec::new();
    for r in rows {
        checks.push(r.map_err(|_| Refusal::new("retire_verify_failed"))?);
    }
    if checks.len() != 1 || checks[0] != "ok" {
        return Err(Refusal::new("retire_verify_failed").into());
    }
    drop(stmt);
    Ok(conn)
}

fn read_verified_pin(conn: &Connection, domain: &str) -> Result<SchemaPin, Failure> {
    let (version, sha256, bytes): (i64, String, Vec<u8>) = conn
        .query_row(
            "SELECT version, sha256, bytes FROM schema_installs ORDER BY version DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|_| Refusal::new("retire_verify_failed"))?;
    let version = u64::try_from(version).map_err(|_| Refusal::new("retire_verify_failed"))?;
    let checked = Schema::check_installed_bytes(&bytes, &BTreeSet::new())
        .map_err(|_| Refusal::new("retire_verify_failed"))?;
    let pin = checked.pin();
    if pin.domain != domain || pin.version != version || pin.sha256 != sha256 {
        return Err(Refusal::new("backup_pin_mismatch").into());
    }
    Ok(pin.clone())
}

fn hash_row(row: &ont_sql::rusqlite::Row<'_>, col_count: usize) -> Result<[u8; 32], Failure> {
    let mut hasher = Sha256::new();
    for idx in 0..col_count {
        let val = row
            .get_ref(idx)
            .map_err(|_| Refusal::new("retire_verify_failed"))?;
        match val {
            ValueRef::Null => hasher.update(b"N"),
            ValueRef::Integer(i) => {
                hasher.update(b"I");
                hasher.update(i.to_be_bytes());
            }
            ValueRef::Real(f) => {
                hasher.update(b"F");
                hasher.update(f.to_bits().to_be_bytes());
            }
            ValueRef::Text(b) => {
                hasher.update(b"T");
                hasher.update((b.len() as u64).to_be_bytes());
                hasher.update(b);
            }
            ValueRef::Blob(b) => {
                hasher.update(b"B");
                hasher.update((b.len() as u64).to_be_bytes());
                hasher.update(b);
            }
        }
    }
    Ok(hasher.finalize().into())
}

/// Canonical ordered row hashes + multiset for a single SQLite table.
fn canonical_table_rows(conn: &Connection, query: &str) -> Result<CanonicalRows, Failure> {
    let mut stmt = conn
        .prepare(query)
        .map_err(|_| Refusal::new("retire_verify_failed"))?;
    let cols = stmt.column_count();
    let rows = stmt
        .query_map([], |row| Ok(hash_row(row, cols)))
        .map_err(|_| Refusal::new("retire_verify_failed"))?;
    let mut ordered = Vec::new();
    let mut multiset: BTreeMap<[u8; 32], usize> = BTreeMap::new();
    for item in rows {
        let h = item.map_err(|_| Refusal::new("retire_verify_failed"))??;
        ordered.push(h);
        *multiset.entry(h).or_insert(0) += 1;
    }
    Ok((ordered, multiset))
}

fn digest_ordered_rows(rows: &[[u8; 32]]) -> String {
    let mut hasher = Sha256::new();
    hasher.update((rows.len() as u64).to_be_bytes());
    for h in rows {
        hasher.update(h);
    }
    hex_lower(&hasher.finalize())
}

const CONTAINMENT_QUERIES: [(&str, &str); 4] = [
    (
        "history",
        "SELECT sequence, type, key, revision, source_revision, observed_at, fresh_until, \
         change, supersedes, coverage, fields, lineage, ingested_at, schema_version \
         FROM history ORDER BY sequence ASC",
    ),
    (
        "action_log",
        "SELECT seq, action_id, action_type, domain, schema_domain, schema_version, actor, \
         submitted_at, parameters, basis, edits, outcome, code, failed, request_id, \
         elapsed_ms, functions FROM action_log ORDER BY seq ASC",
    ),
    (
        "action_edits",
        "SELECT action_seq, ordinal, history_sequence FROM action_edits \
         ORDER BY action_seq ASC, ordinal ASC",
    ),
    (
        "fn_calls",
        "SELECT seq, function, kind, schema_version, schema_sha256, text_sha256, actor, \
         called_at, parameters_sha256, outcome, code, answer, answer_sha256, elapsed_ms, \
         action_seq FROM fn_calls ORDER BY seq ASC",
    ),
];

const FULL_EQUALITY_EXTRA_QUERIES: [(&str, &str); 2] = [
    (
        "schema_installs",
        "SELECT version, sha256, bytes, installed_at, source_repository, source_commit, \
         source_path, principal, host, role, client, plan_sha256, request \
         FROM schema_installs ORDER BY version ASC",
    ),
    (
        "heads",
        "SELECT type, key, fields, revision, sequence, scope, retracted \
         FROM heads ORDER BY type ASC, key ASC",
    ),
];

/// Full-row canonical SHA-256 verification for Phase 3:
/// - `verify_copy_readonly` on both `stale` (if present) and `tier2`
/// - `stale ⊆ authoritative` across `history, action_log, action_edits, fn_calls`
/// - `authoritative == tier2_restored` across all 6 domain tables.
fn verify_phase3_domain(
    domain: &str,
    academy_dir: &Path,
    tier2_dir: &Path,
    stale_sqlite: Option<&Path>,
) -> Result<Value, Failure> {
    let auth_path = academy_dir.join(format!("{domain}.sqlite"));
    let tier2_path = tier2_dir.join(format!("{domain}.sqlite"));

    let auth_conn = open_authoritative_ro_conn(&auth_path)?;
    let auth_pin = read_verified_pin(&auth_conn, domain)?;

    ont_sql::verify_copy_readonly(&tier2_path, &auth_pin).map_err(crate::sql::sql_err)?;
    let tier2_conn = open_immutable_conn(&tier2_path)?;

    let stale_conn = match stale_sqlite {
        Some(p) => {
            ont_sql::verify_copy_readonly(p, &auth_pin).map_err(crate::sql::sql_err)?;
            Some(open_immutable_conn(p)?)
        }
        None => None,
    };

    let mut table_digests = serde_json::Map::new();

    // Verify containment (stale ⊆ authoritative) AND equality (authoritative == tier2)
    // on history, action_log, action_edits, fn_calls.
    for (table, query) in CONTAINMENT_QUERIES {
        let (auth_ord, auth_set) = canonical_table_rows(&auth_conn, query)?;
        let (t2_ord, _) = canonical_table_rows(&tier2_conn, query)?;
        let auth_digest = digest_ordered_rows(&auth_ord);
        let t2_digest = digest_ordered_rows(&t2_ord);
        if auth_digest != t2_digest || auth_ord.len() != t2_ord.len() {
            return Err(Refusal::new("tier2_restore_mismatch")
                .with("domain", json!(domain))
                .with("table", json!(table))
                .into());
        }
        if let Some(ref sc) = stale_conn {
            let (stale_ord, stale_set) = canonical_table_rows(sc, query)?;
            for (row_hash, stale_count) in &stale_set {
                let auth_count = auth_set.get(row_hash).copied().unwrap_or(0);
                if auth_count < *stale_count {
                    return Err(Refusal::new("stale_containment_failed")
                        .with("domain", json!(domain))
                        .with("table", json!(table))
                        .into());
                }
            }
            table_digests.insert(
                table.to_string(),
                json!({
                    "authoritative_sha256": auth_digest,
                    "authoritative_rows": auth_ord.len(),
                    "stale_rows": stale_ord.len(),
                }),
            );
        } else {
            table_digests.insert(
                table.to_string(),
                json!({
                    "authoritative_sha256": auth_digest,
                    "authoritative_rows": auth_ord.len(),
                    "stale_rows": 0,
                }),
            );
        }
    }

    // Verify equality (authoritative == tier2) on schema_installs and heads as well.
    for (table, query) in FULL_EQUALITY_EXTRA_QUERIES {
        let (auth_ord, _) = canonical_table_rows(&auth_conn, query)?;
        let (t2_ord, _) = canonical_table_rows(&tier2_conn, query)?;
        let auth_digest = digest_ordered_rows(&auth_ord);
        let t2_digest = digest_ordered_rows(&t2_ord);
        if auth_digest != t2_digest || auth_ord.len() != t2_ord.len() {
            return Err(Refusal::new("tier2_restore_mismatch")
                .with("domain", json!(domain))
                .with("table", json!(table))
                .into());
        }
        table_digests.insert(
            table.to_string(),
            json!({
                "authoritative_sha256": auth_digest,
                "authoritative_rows": auth_ord.len(),
            }),
        );
    }

    Ok(Value::Object(table_digests))
}

fn retire_stale_v2_inner(
    args: &RetireArgs,
    sql_store: Option<&Path>,
    os_now: u64,
) -> Result<Answer, Failure> {
    // Phase 1.1: Real OS SystemTime::now() >= 1797836220 (2026-12-21T06:57:00Z).
    if os_now < ACADEMY_PRUNE_GATE_EPOCH {
        return Err(Refusal::new("retire_gate_not_reached")
            .with("gate_epoch", json!(ACADEMY_PRUNE_GATE_EPOCH))
            .with("os_epoch", json!(os_now))
            .into());
    }

    let v2_dir = args
        .v2_dir
        .as_deref()
        .or(sql_store)
        .unwrap_or_else(|| Path::new(DEFAULT_V2_DIR));
    let academy_dir = args
        .academy_dir
        .as_deref()
        .unwrap_or_else(|| Path::new(DEFAULT_ACADEMY_DIR));
    let shim_path = args
        .shim
        .as_deref()
        .unwrap_or_else(|| Path::new(DEFAULT_SHIM_PATH));
    let Some(tier2_dir) = args.tier2_dir.as_deref() else {
        return Err(crate::usage::invalid(
            "--tier2-dir",
            "directory containing decrypted Tier-2 academy_memory.sqlite and academy_read.sqlite",
        )
        .into());
    };

    // Phase 1.2: Verify authoritative academy dir exists, is real directory (no symlink), mode 0700.
    let academy_dirfd = open_dir_nofollow(academy_dir).map_err(|_| {
        Refusal::new("academy_dir_invalid").with("reason", json!("missing_or_not_directory"))
    })?;
    let academy_st = fstat(&academy_dirfd).map_err(|_| Refusal::new("academy_dir_invalid"))?;
    if FileType::from_raw_mode(academy_st.st_mode) != FileType::Directory
        || (academy_st.st_mode & 0o777) != 0o700
    {
        return Err(Refusal::new("academy_dir_invalid")
            .with("reason", json!("mode_must_be_0700"))
            .into());
    }

    // Phase 1.3: Verify edu-academy-memory shim targets academy_dir (and not v2_dir).
    verify_shim_targets_academy(shim_path, academy_dir, v2_dir)?;

    // Open v2_dir and tier2_dir without following symlinks.
    let v2_dirfd = open_dir_nofollow(v2_dir).map_err(|_| Refusal::new("store_not_found"))?;
    let v2_st = fstat(&v2_dirfd).map_err(|_| Refusal::new("store_not_found"))?;
    let tier2_dirfd =
        open_dir_nofollow(tier2_dir).map_err(|_| Refusal::new("tier2_dir_invalid"))?;

    // Phase 1.4: Dual flock(LOCK_EX) on v2/.retire.lock & academy/.backup.lock.
    let _retire_lock = open_lock_ex_nb(&v2_dirfd, ".retire.lock")?;
    let _backup_lock = open_lock_ex_nb(&academy_dirfd, ".backup.lock")?;

    // Phase 1.5: 3-case startup recovery on v2/.retire-quarantine-*.
    let recovered = recover_quarantines(&v2_dirfd)?;

    // Phase 1.6: Discover candidate stale files in v2/ and check regular non-symlink st_nlink == 1.
    let v2_names = list_dir_names(&v2_dirfd)
        .map_err(|_| Failure::Internal(crate::internal!("retire_list_failed")))?;
    let candidates: Vec<String> = v2_names
        .into_iter()
        .filter(|n| is_candidate_stale_name(n))
        .collect();
    if candidates.is_empty() {
        return Ok(Answer::Plain(json!({
            "status": "ok",
            "already_retired": true,
            "recovered": recovered,
            "retired": []
        })));
    }
    for name in &candidates {
        verify_regular_nlink_one_in_dir(&v2_dirfd, name)?;
    }
    for dom in ACADEMY_DOMAINS {
        let fname = format!("{dom}.sqlite");
        verify_regular_nlink_one_in_dir(&academy_dirfd, &fname)?;
        verify_regular_nlink_one_in_dir(&tier2_dirfd, &fname)?;
    }

    // Phase 2: Create 0700 same-FS v2/.retire-quarantine-<uuid>/ (O_DIRECTORY|O_NOFOLLOW).
    let uuid = generate_uuid_v4()?;
    let q_name = format!("{QUARANTINE_PREFIX}{uuid}");
    let q_path = v2_dir.join(&q_name);
    mkdirat(&v2_dirfd, q_name.as_str(), Mode::from_raw_mode(0o700))
        .map_err(|_| Failure::Internal(crate::internal!("retire_mkdir_failed")))?;
    fsync(&v2_dirfd).map_err(|_| Failure::Internal(crate::internal!("retire_fsync_failed")))?;
    let q_dirfd = openat(
        &v2_dirfd,
        q_name.as_str(),
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| Failure::Internal(crate::internal!("retire_open_quarantine_failed")))?;
    let q_st =
        fstat(&q_dirfd).map_err(|_| Failure::Internal(crate::internal!("retire_stat_failed")))?;
    if q_st.st_dev != v2_st.st_dev || (q_st.st_mode & 0o777) != 0o700 {
        drop(q_dirfd);
        let _ = unlinkat(&v2_dirfd, q_name.as_str(), AtFlags::REMOVEDIR);
        let _ = fsync(&v2_dirfd);
        return Err(Failure::Internal(crate::internal!(
            "retire_quarantine_invalid"
        )));
    }

    // Phase 2.1: Rename-first all candidate files into quarantine + fsync(v2_dirfd).
    let mut moved = Vec::with_capacity(candidates.len());
    for name in &candidates {
        let rename_res = if let Some(injected) = take_phase2_rename_fault(moved.len()) {
            Err(injected)
        } else {
            renameat_with(
                &v2_dirfd,
                name.as_str(),
                &q_dirfd,
                name.as_str(),
                RenameFlags::NOREPLACE,
            )
        };
        if let Err(_err) = rename_res {
            let _ = fsync(&v2_dirfd);
            let _ = fsync(&q_dirfd);
            restore_quarantine_noreplace(&v2_dirfd, q_dirfd, &q_name, &moved)?;
            return Err(Failure::Internal(crate::internal!(
                "retire_phase2_rename_failed"
            )));
        }
        moved.push(name.clone());
    }
    if fsync(&v2_dirfd).and_then(|()| fsync(&q_dirfd)).is_err() {
        restore_quarantine_noreplace(&v2_dirfd, q_dirfd, &q_name, &moved)?;
        return Err(Failure::Internal(crate::internal!("retire_fsync_failed")));
    }

    // Helper closure for rolling back Phase 2/3 cleanly with RENAME_NOREPLACE and 0 deletions.
    let rollback_on = |q_fd: OwnedFd, cause: Failure| -> Result<Answer, Failure> {
        restore_quarantine_noreplace(&v2_dirfd, q_fd, &q_name, &moved)?;
        Err(cause)
    };

    // Phase 2.2: ONLY AFTER rename-first + fsync(v2_dirfd):
    // scan /proc/*/fd for (st_dev, st_ino) AND run non-blocking fcntl(F_SETLK, F_WRLCK) probe.
    let mut target_inodes = BTreeSet::new();
    for name in &moved {
        let st = match statat(&q_dirfd, name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(s) => s,
            Err(_) => {
                return rollback_on(
                    q_dirfd,
                    Failure::Internal(crate::internal!("retire_stat_failed")),
                );
            }
        };
        target_inodes.insert((st.st_dev, st.st_ino));
    }
    match scan_proc_open_fds(&target_inodes) {
        Ok(Some(_)) => {
            return rollback_on(q_dirfd, Refusal::new("stale_file_in_use").into());
        }
        Ok(None) => {}
        Err(e) => return rollback_on(q_dirfd, e),
    }
    for name in &moved {
        if let Err(e) = probe_wrlck_in_dir(&q_dirfd, name) {
            return rollback_on(q_dirfd, e);
        }
    }

    // Phase 3: Capture (st_dev, st_ino, st_nlink==1, sha256) for every quarantined file.
    let mut pinned = Vec::with_capacity(moved.len());
    for name in &moved {
        match pin_file_in_dir(&q_dirfd, name, true) {
            Ok(pin) => pinned.push(pin),
            Err(e) => return rollback_on(q_dirfd, e),
        }
        // Fail closed on non-empty uncheckpointed -wal or -journal sidecar:
        // immutable=1 ignores WAL frames, so never silently discard uncheckpointed data.
        if name.ends_with("-wal") || name.ends_with("-journal") {
            let st = match statat(&q_dirfd, name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
                Ok(s) => s,
                Err(_) => {
                    return rollback_on(
                        q_dirfd,
                        Failure::Internal(crate::internal!("retire_stat_failed")),
                    );
                }
            };
            if st.st_size > 0 {
                return rollback_on(q_dirfd, Refusal::new("stale_wal_uncheckpointed").into());
            }
        }
    }

    // Ensure no orphaned sidecar without its domain .sqlite file.
    let moved_set: BTreeSet<&str> = moved.iter().map(String::as_str).collect();
    for dom in ACADEMY_DOMAINS {
        let base = format!("{dom}.sqlite");
        let has_sidecar = SIDECARS
            .iter()
            .any(|s| moved_set.contains(format!("{base}{s}").as_str()));
        if has_sidecar && !moved_set.contains(base.as_str()) {
            return rollback_on(q_dirfd, Refusal::new("stale_orphan_sidecar").into());
        }
    }

    // Phase 3.1: verify_copy_readonly + full-row canonical SHA-256 containment
    // (stale ⊆ authoritative across history, action_log, action_edits, fn_calls)
    // + Tier-2 decrypted restore SHA-256 equality (authoritative == tier2_restored)
    // for BOTH domains.
    let mut domain_proofs = serde_json::Map::new();
    for dom in ACADEMY_DOMAINS {
        let base = format!("{dom}.sqlite");
        let stale_path = if moved_set.contains(base.as_str()) {
            Some(q_path.join(&base))
        } else {
            None
        };
        match verify_phase3_domain(dom, academy_dir, tier2_dir, stale_path.as_deref()) {
            Ok(proof) => {
                domain_proofs.insert(dom.to_string(), proof);
            }
            Err(e) => return rollback_on(q_dirfd, e),
        }
    }

    // Optional test seam to simulate a mid-Phase-3 mutation before re-verification.
    if let Some(hook) = take_phase3_before_reverify_hook() {
        hook(&q_path);
    }

    // Phase 3.2: Re-verify (st_dev, st_ino, st_nlink==1, sha256) for every quarantined file.
    for orig in &pinned {
        match pin_file_in_dir(&q_dirfd, &orig.name, true) {
            Ok(after) if after == *orig => {}
            Ok(_) => {
                return rollback_on(q_dirfd, Refusal::new("stale_pin_mismatch").into());
            }
            Err(e) => return rollback_on(q_dirfd, e),
        }
    }

    // Phase 4: Durable COMMITTED tombstone + ordered unlinkat/fsync/rmdir cleanup.
    let committed_fd = openat(
        &q_dirfd,
        COMMITTED_NAME,
        OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )
    .map_err(|_| Failure::Internal(crate::internal!("retire_commit_failed")))?;
    let tombstone = json!({
        "quarantine": q_name,
        "committed_at": os_now,
        "files": pinned.iter().map(|p| json!({"name": p.name, "sha256": p.sha256})).collect::<Vec<_>>()
    });
    let mut committed_file = std::fs::File::from(committed_fd);
    committed_file
        .write_all(tombstone.to_string().as_bytes())
        .and_then(|()| committed_file.write_all(b"\n"))
        .map_err(|_| Failure::Internal(crate::internal!("retire_commit_failed")))?;
    fsync(committed_file.as_fd())
        .map_err(|_| Failure::Internal(crate::internal!("retire_fsync_failed")))?;
    drop(committed_file);
    fsync(&q_dirfd).map_err(|_| Failure::Internal(crate::internal!("retire_fsync_failed")))?;

    // Unlink all quarantined data files (post-COMMITTED point of no return).
    for (idx, name) in moved.iter().enumerate() {
        if let Some(_injected) = take_phase4_unlink_fault(idx) {
            let _ = fsync(&q_dirfd);
            return Err(Failure::Internal(crate::internal!(
                "retire_phase4_unlink_failed"
            )));
        }
        unlinkat(&q_dirfd, name.as_str(), AtFlags::empty())
            .map_err(|_| Failure::Internal(crate::internal!("retire_phase4_unlink_failed")))?;
    }
    fsync(&q_dirfd).map_err(|_| Failure::Internal(crate::internal!("retire_fsync_failed")))?;
    unlinkat(&q_dirfd, COMMITTED_NAME, AtFlags::empty())
        .map_err(|_| Failure::Internal(crate::internal!("retire_phase4_unlink_failed")))?;
    fsync(&q_dirfd).map_err(|_| Failure::Internal(crate::internal!("retire_fsync_failed")))?;
    drop(q_dirfd);
    unlinkat(&v2_dirfd, q_name.as_str(), AtFlags::REMOVEDIR)
        .map_err(|_| Failure::Internal(crate::internal!("retire_rmdir_failed")))?;
    fsync(&v2_dirfd).map_err(|_| Failure::Internal(crate::internal!("retire_fsync_failed")))?;

    Ok(Answer::Plain(json!({
        "status": "ok",
        "already_retired": false,
        "recovered": recovered,
        "retired": pinned.iter().map(|p| json!({"name": p.name, "sha256": p.sha256})).collect::<Vec<_>>(),
        "domains": domain_proofs
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_this_command_writes_are_parsed_and_others_are_not() {
        assert_eq!(
            parse_name("ontology-20261111T060400Z.sqlite"),
            Some(("20261111T060400Z".into(), 1))
        );
        assert_eq!(
            parse_name("ontology-20261111T060400Z-12.sqlite"),
            Some(("20261111T060400Z".into(), 12))
        );
        for bad in [
            "ontology-foo.sqlite",
            "notes.txt",
            "ontology-20261111T060400Z.sqlite.bak",
            "ontology-20261111T060400Z-.sqlite",
            "ontology-20261111T06040Z.sqlite",
            "ontology-2026111xT060400Z.sqlite",
        ] {
            assert_eq!(parse_name(bad), None, "{bad}");
        }
    }
}
