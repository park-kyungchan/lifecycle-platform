//! FD-pinned backup artifact verification (`MF3-4`, `N4-6`, zero `unsafe`).
//!
//! Shared by `ont pg` and `ont-pg-corpus` so both root-run (`work`) and
//! container-uid-999 (`corpus`) DDL operations enforce identical path,
//! ownership (`uid == 0`), mode (`mode & 0o027 == 0`), `O_NOFOLLOW`, size,
//! and streaming SHA-256 verification against [`DEFAULT_BACKUP_ROOT`].
use crate::ddl_ops::{DdlError, VerifiedBackup};
use rustix::fs::{CWD, FileType, Mode, OFlags, fstat, openat};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

/// Compile-time canonical verifier backup root (`N4-6`: never from CLI flag or env var).
pub const DEFAULT_BACKUP_ROOT: &str = "/var/lib/agent-platform/pg/ddl-backups";
/// Maximum manifest JSON file size (bytes).
const MAX_MANIFEST_BYTES: u64 = 65_536;

fn verify_stat_dir(stat: &rustix::fs::Stat, path: &Path) -> Result<(), DdlError> {
    if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
        return Err(DdlError::new(
            "pg_backup_invalid",
            format!("not a directory: {}", path.display()),
        ));
    }
    if stat.st_uid != 0 {
        return Err(DdlError::new(
            "pg_backup_invalid",
            format!("directory not owned by uid 0: {}", path.display()),
        ));
    }
    if stat.st_mode & 0o027 != 0 {
        return Err(DdlError::new(
            "pg_backup_invalid",
            format!(
                "directory mode {:o} violates mode & 0o027 == 0: {}",
                stat.st_mode & 0o777,
                path.display()
            ),
        ));
    }
    Ok(())
}

fn verify_stat_file(stat: &rustix::fs::Stat, path: &Path) -> Result<(), DdlError> {
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(DdlError::new(
            "pg_backup_invalid",
            format!("not a regular file: {}", path.display()),
        ));
    }
    if stat.st_uid != 0 {
        return Err(DdlError::new(
            "pg_backup_invalid",
            format!("file not owned by uid 0: {}", path.display()),
        ));
    }
    if stat.st_mode & 0o027 != 0 {
        return Err(DdlError::new(
            "pg_backup_invalid",
            format!(
                "file mode {:o} violates mode & 0o027 == 0: {}",
                stat.st_mode & 0o777,
                path.display()
            ),
        ));
    }
    Ok(())
}

/// Open `target` under `root` component-by-component with `O_NOFOLLOW`,
/// asserting every directory from `root` downward is owned by `uid == 0` with
/// `mode & 0o027 == 0`, and that `target` is a regular file owned by `uid == 0`
/// with `mode & 0o027 == 0` (`MF3-4`, `N4-6`).
fn open_pinned_under_root(root: &Path, target: &Path) -> Result<File, DdlError> {
    let rel = target.strip_prefix(root).map_err(|_| {
        DdlError::new(
            "pg_backup_invalid",
            format!(
                "path {} is outside canonical backup root {}",
                target.display(),
                root.display()
            ),
        )
    })?;
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(c) => parts.push(c),
            _ => {
                return Err(DdlError::new(
                    "pg_backup_invalid",
                    format!("disallowed path component in {}", target.display()),
                ));
            }
        }
    }
    let Some((file_name, parent_parts)) = parts.split_last() else {
        return Err(DdlError::new(
            "pg_backup_invalid",
            "backup path is a directory",
        ));
    };
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut dir_fd = openat(CWD, root, dir_flags, Mode::empty()).map_err(|e| {
        DdlError::new(
            "pg_backup_invalid",
            format!("cannot open backup root {}: {e}", root.display()),
        )
    })?;
    let root_stat = fstat(&dir_fd)
        .map_err(|e| DdlError::new("pg_backup_invalid", format!("fstat backup root: {e}")))?;
    verify_stat_dir(&root_stat, root)?;
    let mut walked = root.to_path_buf();
    for seg in parent_parts {
        walked.push(seg);
        let next = openat(&dir_fd, *seg, dir_flags, Mode::empty()).map_err(|e| {
            DdlError::new(
                "pg_backup_invalid",
                format!("openat dir {}: {e}", walked.display()),
            )
        })?;
        let st = fstat(&next).map_err(|e| {
            DdlError::new(
                "pg_backup_invalid",
                format!("fstat dir {}: {e}", walked.display()),
            )
        })?;
        verify_stat_dir(&st, &walked)?;
        dir_fd = next;
    }
    let file_flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file_fd = openat(&dir_fd, *file_name, file_flags, Mode::empty()).map_err(|e| {
        DdlError::new(
            "pg_backup_invalid",
            format!("openat file {}: {e}", target.display()),
        )
    })?;
    let st = fstat(&file_fd).map_err(|e| {
        DdlError::new(
            "pg_backup_invalid",
            format!("fstat file {}: {e}", target.display()),
        )
    })?;
    verify_stat_file(&st, target)?;
    Ok(File::from(file_fd))
}

/// Verify manifest + dump artifacts using FD-pinned `openat`/`O_NOFOLLOW`/`fstat`
/// under compile-time [`DEFAULT_BACKUP_ROOT`] (`N4-6`) and streaming SHA-256.
pub fn load_verified_backup(manifest_path: &Path) -> Result<VerifiedBackup, DdlError> {
    load_verified_backup_with_root(Path::new(DEFAULT_BACKUP_ROOT), manifest_path)
}

/// Same as [`load_verified_backup`] with an explicit root (for unit tests).
pub fn load_verified_backup_with_root(
    root: &Path,
    manifest_path: &Path,
) -> Result<VerifiedBackup, DdlError> {
    let manifest_file = open_pinned_under_root(root, manifest_path)?;
    let meta = manifest_file
        .metadata()
        .map_err(|e| DdlError::new("pg_backup_invalid", format!("manifest metadata: {e}")))?;
    if meta.size() > MAX_MANIFEST_BYTES {
        return Err(DdlError::new(
            "pg_backup_invalid",
            format!("manifest exceeds {MAX_MANIFEST_BYTES} bytes"),
        ));
    }
    let mut bytes = Vec::new();
    manifest_file
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| DdlError::new("pg_backup_invalid", format!("read manifest: {e}")))?;
    let v: Value = serde_json::from_slice(&bytes)
        .map_err(|e| DdlError::new("pg_backup_invalid", format!("manifest JSON: {e}")))?;
    let str_field = |k: &str| -> Result<String, DdlError> {
        v.get(k)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| DdlError::new("pg_backup_invalid", format!("missing {k}")))
    };
    let u64_field = |k: &str| -> Result<u64, DdlError> {
        v.get(k)
            .and_then(Value::as_u64)
            .ok_or_else(|| DdlError::new("pg_backup_invalid", format!("missing {k}")))
    };
    let bool_field = |k: &str| -> Result<bool, DdlError> {
        v.get(k)
            .and_then(Value::as_bool)
            .ok_or_else(|| DdlError::new("pg_backup_invalid", format!("missing {k}")))
    };
    let str_vec = |k: &str| -> Result<Vec<String>, DdlError> {
        let arr = v
            .get(k)
            .and_then(Value::as_array)
            .ok_or_else(|| DdlError::new("pg_backup_invalid", format!("missing {k}")))?;
        Ok(arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect())
    };
    let format = str_field("format")?;
    let database = str_field("database")?;
    let pg_schema = str_field("pg_schema")?;
    let dump_path = str_field("dump_path")?;
    let dump_sha256 = str_field("dump_sha256")?.to_ascii_lowercase();
    let dump_bytes = u64_field("dump_bytes")?;
    let schema_version = u64_field("schema_version")?;
    let schema_sha256 = str_field("schema_sha256")?.to_ascii_lowercase();
    let toc_verified = bool_field("toc_verified")?;
    let toc_tables = str_vec("toc_tables")?;
    let toc_partitions = str_vec("toc_partitions")?;
    let staging_restore_verified = bool_field("staging_restore_verified")?;
    let created_at = v
        .get("created_at")
        .and_then(Value::as_i64)
        .ok_or_else(|| DdlError::new("pg_backup_invalid", "missing created_at"))?;

    // Open dump artifact under the SAME canonical root, verify stat + streaming SHA-256.
    let mut dump_file = open_pinned_under_root(root, Path::new(&dump_path))?;
    let dump_meta = dump_file
        .metadata()
        .map_err(|e| DdlError::new("pg_backup_invalid", format!("dump metadata: {e}")))?;
    if dump_meta.size() != dump_bytes {
        return Err(DdlError::new(
            "pg_backup_invalid",
            format!(
                "dump size mismatch: file={} manifest={dump_bytes}",
                dump_meta.size()
            ),
        ));
    }
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = dump_file
            .read(&mut buf)
            .map_err(|e| DdlError::new("pg_backup_invalid", format!("read dump: {e}")))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let actual_sha: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if actual_sha != dump_sha256 {
        return Err(DdlError::new(
            "pg_backup_invalid",
            format!("dump sha256 mismatch: actual={actual_sha} manifest={dump_sha256}"),
        ));
    }
    Ok(VerifiedBackup {
        format,
        database,
        pg_schema,
        dump_path,
        dump_sha256,
        dump_bytes,
        schema_version,
        schema_sha256,
        toc_verified,
        toc_tables,
        toc_partitions,
        staging_restore_verified,
        created_at,
    })
}
