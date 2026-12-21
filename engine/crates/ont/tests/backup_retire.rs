//! Tests for academy OS-clock backup pruning gate, in-process locked Tier-1
//! verification with `(dev, ino, sha256)` pinning, `--no-prune`, and the
//! 4-phase POSIX/SQLite `ont backup retire-stale-v2` contract including all
//! 4 crash/syscall-failure fixtures and negative fixtures.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use ont::backup::{
    __probe_wrlck_file, __retire_stale_v2_with_os_now, __set_retire_fault_hook,
    __take_domains_with_os_now, ACADEMY_PRUNE_GATE_EPOCH, RetireArgs, RetireFault,
};
use ont::{Answer, Failure};
use ont_core::{Coverage, Knowledge, Lineage, Namespace, Observation, Scope};
use ont_sql::{ActionRow, Edit, FnCall, Install, Store};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct Temp(PathBuf);
impl Temp {
    fn new(tag: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ont-backup-retire-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn academy_schema(domain: &str, obj: &str) -> Vec<u8> {
    serde_json::to_vec_pretty(&json!({
        "format": "ontology-schema/v1",
        "domain": domain,
        "version": 1,
        "namespace": {"instance": "test", "account": domain},
        "object_types": {
            obj: {
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "properties": {
                    "label": {"type": "string", "required": true}
                }
            }
        },
        "action_types": {},
        "functions": {
            "synthetic_lookup": {
                "description": "Synthetic test lookup function.",
                "parameters": {},
                "program": "/bin/cat",
                "answer_bytes": 4096,
                "timeout_ms": 10000
            }
        },
        "grants": [{
            "principal": "agent",
            "scope": {},
            "read": [obj],
            "derive": [],
            "actions": [],
            "functions": ["synthetic_lookup"]
        }]
    }))
    .unwrap()
}

fn seed_domain_rows(
    store: &mut Store,
    domain: &str,
    obj: &str,
    key: &str,
    label: &str,
    seq_t: u64,
) {
    let mut fields = BTreeMap::new();
    fields.insert("label".to_string(), Knowledge::Value(json!(label)));
    let obs = Observation {
        revision: format!("r-{key}-{seq_t}"),
        source_revision: format!("sr-{key}-{seq_t}"),
        observed_at: seq_t,
        fresh_until: seq_t + 3600,
        change: ont_core::Change::Initial,
        supersedes: None,
        coverage: Coverage::Complete,
        fields,
        lineage: Lineage {
            artifact_sha256: "d".repeat(64),
            pointer: "/".to_string(),
        },
    };
    let edit = Edit {
        object_type: obj.to_string(),
        key: key.to_string(),
        scope: Scope::domain(
            Namespace {
                instance: "test".to_string(),
                account: domain.to_string(),
            },
            domain,
            BTreeMap::new(),
        )
        .unwrap(),
        observation: obs,
        ingested_at: seq_t,
    };
    store
        .write(domain, |w| {
            let hist_seq = w.append(&edit)?;
            let action = ActionRow {
                action_id: Some(format!("act-{domain}-{key}-{seq_t}")),
                action_type: "seed_record".to_string(),
                actor: json!({"principal": "agent"}),
                submitted_at: seq_t,
                parameters: json!({"key": key}),
                basis: json!([]),
                edits: vec![hist_seq],
                outcome: "applied".to_string(),
                code: None,
                failed: None,
                request_id: Some(format!("req-{domain}-{key}-{seq_t}")),
                elapsed_ms: Some(1),
                functions: Vec::new(),
            };
            let act_seq = w.log_action(&action)?;
            w.log_fn_call(&FnCall {
                function: "synthetic_lookup".to_string(),
                kind: "program".to_string(),
                text_sha256: "a".repeat(64),
                actor: json!({"principal": "agent"}),
                called_at: seq_t,
                parameters_sha256: "b".repeat(64),
                answer: Ok(json!({"ok": true})),
                elapsed_ms: 1,
                action_seq: Some(u64::try_from(act_seq).unwrap()),
            })?;
            Ok(())
        })
        .unwrap();
}

struct RetireBed {
    _temp: Temp,
    v2_dir: PathBuf,
    academy_dir: PathBuf,
    tier2_dir: PathBuf,
    shim_path: PathBuf,
}

impl RetireBed {
    fn new(tag: &str) -> Self {
        let temp = Temp::new(tag);
        let v2_dir = temp.0.join("v2");
        let academy_dir = temp.0.join("academy");
        let tier2_dir = temp.0.join("tier2");
        let shim_path = temp.0.join("edu-academy-memory");
        fs::create_dir_all(&v2_dir).unwrap();
        fs::create_dir_all(&academy_dir).unwrap();
        fs::set_permissions(&academy_dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir_all(&tier2_dir).unwrap();

        // Populate v2/ with stale academy_memory, academy_read, and unrelated work domain.
        {
            let mut v2_store = Store::open(&v2_dir).unwrap();
            let inst = Install {
                installed_at: 100,
                ..Install::default()
            };
            v2_store
                .install_schema(&academy_schema("academy_memory", "note"), &inst)
                .unwrap();
            v2_store
                .install_schema(&academy_schema("academy_read", "view_item"), &inst)
                .unwrap();
            v2_store
                .install_schema(&academy_schema("work", "ticket"), &inst)
                .unwrap();
            seed_domain_rows(&mut v2_store, "academy_memory", "note", "n1", "alpha", 1000);
            seed_domain_rows(
                &mut v2_store,
                "academy_read",
                "view_item",
                "v1",
                "beta",
                1001,
            );
            seed_domain_rows(&mut v2_store, "work", "ticket", "w1", "keep-work", 1002);
        }

        // Checkpoint v2/ stale files cleanly so WAL has 0 uncheckpointed frames,
        // and copy them into authoritative academy/ as baseline.
        for dom in ["academy_memory", "academy_read"] {
            let src = v2_dir.join(format!("{dom}.sqlite"));
            let conn = rusqlite::Connection::open(&src).unwrap();
            let _: (i64, i64, i64) = conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .unwrap();
            drop(conn);
            fs::copy(&src, academy_dir.join(format!("{dom}.sqlite"))).unwrap();
        }

        // Add post-cutover rows to authoritative academy/ (proving stale ⊆ authoritative).
        {
            let mut auth_store = Store::open(&academy_dir).unwrap();
            seed_domain_rows(
                &mut auth_store,
                "academy_memory",
                "note",
                "n2",
                "post-cutover-mem",
                2000,
            );
            seed_domain_rows(
                &mut auth_store,
                "academy_read",
                "view_item",
                "v2",
                "post-cutover-read",
                2001,
            );
            // Create decrypted Tier-2 backups of authoritative via VACUUM INTO (`backup_to`).
            for dom in ["academy_memory", "academy_read"] {
                let target = tier2_dir.join(format!("{dom}.sqlite"));
                auth_store.backup_to(dom, &target).unwrap();
                let pin = auth_store.schema_set().pin(dom).unwrap().clone();
                ont_sql::verify_copy(&target, &pin).unwrap();
            }
        }

        // Write valid executable shim pointing to academy_dir.
        let shim_body = format!(
            "#!/usr/bin/env bash\nexec ont --sql-store \"{}/\" \"$@\"\n",
            academy_dir.display()
        );
        fs::write(&shim_path, shim_body).unwrap();
        fs::set_permissions(&shim_path, fs::Permissions::from_mode(0o755)).unwrap();

        Self {
            _temp: temp,
            v2_dir,
            academy_dir,
            tier2_dir,
            shim_path,
        }
    }

    fn args(&self) -> RetireArgs {
        RetireArgs {
            v2_dir: Some(self.v2_dir.clone()),
            academy_dir: Some(self.academy_dir.clone()),
            shim: Some(self.shim_path.clone()),
            tier2_dir: Some(self.tier2_dir.clone()),
        }
    }
}

fn sorted_entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn refusal_code(res: &Result<Answer, Failure>) -> &str {
    match res {
        Err(Failure::Refused(r)) => r.code,
        other => panic!("expected refusal, got {other:?}"),
    }
}

#[test]
fn academy_backup_gates_prune_on_os_clock_not_ctx_now_and_supports_no_prune() {
    let temp = Temp::new("backup-gate");
    let store_dir = temp.0.join("academy");
    fs::create_dir_all(&store_dir).unwrap();
    {
        let mut store = Store::open(&store_dir).unwrap();
        let inst = Install {
            installed_at: 100,
            ..Install::default()
        };
        store
            .install_schema(&academy_schema("academy_memory", "note"), &inst)
            .unwrap();
        store
            .install_schema(&academy_schema("academy_read", "view_item"), &inst)
            .unwrap();
        seed_domain_rows(&mut store, "academy_memory", "note", "k1", "v1", 500);
    }

    // Pre-gate OS clock (even with ctx.now way past gate = 2_000_000_000!):
    // 5 backups must all stay on disk (0 pruned), with zero WAL/SHM sidecars in backup/.
    for i in 0..5u64 {
        let (files, ret_fail) = __take_domains_with_os_now(
            &store_dir,
            2_000_000_000 + i,
            false,
            ACADEMY_PRUNE_GATE_EPOCH - 1,
        )
        .unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(ret_fail, None);
    }
    let backup_dir = store_dir.join("backup");
    let pre_gate_entries = sorted_entries(&backup_dir);
    assert_eq!(
        pre_gate_entries.len(),
        10,
        "pre-gate must keep all 5 snapshots x 2 domains: {pre_gate_entries:?}"
    );
    assert!(
        !pre_gate_entries
            .iter()
            .any(|n| n.ends_with("-wal") || n.ends_with("-shm")),
        "verify_copy_readonly must leave zero WAL/SHM sidecars: {pre_gate_entries:?}"
    );

    // Post-gate with --no-prune: still prunes nothing (now 6 x 2 = 12 files).
    let (files, ret_fail) =
        __take_domains_with_os_now(&store_dir, 2_000_000_100, true, ACADEMY_PRUNE_GATE_EPOCH)
            .unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(ret_fail, None);
    assert_eq!(sorted_entries(&backup_dir).len(), 12);

    // Post-gate without --no-prune: prunes to newest 3 per domain (6 files total).
    let (files, ret_fail) =
        __take_domains_with_os_now(&store_dir, 2_000_000_200, false, ACADEMY_PRUNE_GATE_EPOCH)
            .unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(ret_fail, None);
    let post_gate_entries = sorted_entries(&backup_dir);
    assert_eq!(
        post_gate_entries.len(),
        6,
        "post-gate must retain newest 3 per domain: {post_gate_entries:?}"
    );

    // --verify-receipt is forbidden and refused as invalid_argument.
    let args: Vec<String> = [
        "--sql-store",
        store_dir.to_str().unwrap(),
        "backup",
        "--verify-receipt",
        "/tmp/fake.json",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let out = ont::run(&args, &b""[..], 0, 0);
    assert_eq!(out.code, 2);
    let v: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(v["code"], "invalid_argument");

    // Exclusive .backup.lock contention returns store_busy.
    let lock_file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(store_dir.join(".backup.lock"))
        .unwrap();
    rustix::fs::flock(&lock_file, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let err =
        __take_domains_with_os_now(&store_dir, 2_000_000_300, false, ACADEMY_PRUNE_GATE_EPOCH)
            .unwrap_err();
    match err {
        Failure::Refused(r) => assert_eq!(r.code, "store_busy"),
        other => panic!("expected store_busy, got {other:?}"),
    }
}

#[test]
fn retire_stale_v2_happy_path_and_idempotent_rerun() {
    let bed = RetireBed::new("happy");
    let work_before = fs::read(bed.v2_dir.join("work.sqlite")).unwrap();

    // Plant empty 0-byte -wal and -shm beside academy_memory.sqlite to verify sidecar retirement.
    fs::write(bed.v2_dir.join("academy_memory.sqlite-wal"), b"").unwrap();
    fs::write(bed.v2_dir.join("academy_memory.sqlite-shm"), b"").unwrap();

    let ans = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH).unwrap();
    let Answer::Plain(body) = ans else {
        panic!("expected plain answer");
    };
    assert_eq!(body["status"], "ok");
    assert_eq!(body["already_retired"], false);

    // Stale academy files and quarantine dirs are gone; work.sqlite is intact.
    let remaining = sorted_entries(&bed.v2_dir);
    assert!(
        !remaining.iter().any(|n| n.starts_with("academy_")),
        "{remaining:?}"
    );
    assert!(
        !remaining
            .iter()
            .any(|n| n.starts_with(".retire-quarantine-")),
        "{remaining:?}"
    );
    assert_eq!(
        fs::read(bed.v2_dir.join("work.sqlite")).unwrap(),
        work_before
    );

    // Authoritative and tier2 remain untouched.
    assert!(bed.academy_dir.join("academy_memory.sqlite").is_file());
    assert!(bed.academy_dir.join("academy_read.sqlite").is_file());
    assert!(bed.tier2_dir.join("academy_memory.sqlite").is_file());
    assert!(bed.tier2_dir.join("academy_read.sqlite").is_file());

    // Idempotent second run reports already_retired = true.
    let rerun = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH).unwrap();
    let Answer::Plain(body2) = rerun else {
        panic!("expected plain answer");
    };
    assert_eq!(body2["already_retired"], true);
    assert_eq!(body2["retired"], json!([]));
}

#[test]
fn retire_fixture1_case_c_mid_phase2_rollback_and_startup_recovery() {
    let bed = RetireBed::new("case-c");
    let mem_bytes = fs::read(bed.v2_dir.join("academy_memory.sqlite")).unwrap();
    let read_bytes = fs::read(bed.v2_dir.join("academy_read.sqlite")).unwrap();

    // (a) Mid-Phase-2 failure after 1st rename rolls back cleanly via RENAME_NOREPLACE, 0 deletions.
    __set_retire_fault_hook(Some(RetireFault::Phase2RenameFailAfter(1)));
    let err = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH);
    __set_retire_fault_hook(None);
    assert!(err.is_err());
    assert_eq!(
        fs::read(bed.v2_dir.join("academy_memory.sqlite")).unwrap(),
        mem_bytes
    );
    assert_eq!(
        fs::read(bed.v2_dir.join("academy_read.sqlite")).unwrap(),
        read_bytes
    );
    assert!(
        !sorted_entries(&bed.v2_dir)
            .iter()
            .any(|n| n.starts_with(".retire-quarantine-"))
    );

    // (b) Simulated hard crash mid-Phase-2: one file already moved to quarantine without COMMITTED.
    let q_dir = bed.v2_dir.join(".retire-quarantine-crash-mid-p2");
    fs::create_dir(&q_dir).unwrap();
    fs::set_permissions(&q_dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::rename(
        bed.v2_dir.join("academy_memory.sqlite"),
        q_dir.join("academy_memory.sqlite"),
    )
    .unwrap();

    let ans = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH).unwrap();
    let Answer::Plain(body) = ans else {
        panic!("expected plain answer");
    };
    assert_eq!(body["recovered"][0]["case"], "C_restored");
    assert!(!q_dir.exists());
    assert!(!bed.v2_dir.join("academy_memory.sqlite").exists());
    assert!(!bed.v2_dir.join("academy_read.sqlite").exists());
}

#[test]
fn retire_fixture2_partial_reverse_renameat_eexist_and_eio_preserve_split_state() {
    // Subcase 2a: Real kernel EEXIST on 2nd file during Case C reverse-renameat.
    {
        let bed = RetireBed::new("split-eexist");
        let orig_mem = fs::read(bed.v2_dir.join("academy_memory.sqlite")).unwrap();
        let orig_read = fs::read(bed.v2_dir.join("academy_read.sqlite")).unwrap();
        let conflict_bytes = b"preexisting-conflicting-v2-file".to_vec();

        let q_dir = bed.v2_dir.join(".retire-quarantine-split-eexist");
        fs::create_dir(&q_dir).unwrap();
        fs::set_permissions(&q_dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::rename(
            bed.v2_dir.join("academy_memory.sqlite"),
            q_dir.join("academy_memory.sqlite"),
        )
        .unwrap();
        fs::rename(
            bed.v2_dir.join("academy_read.sqlite"),
            q_dir.join("academy_read.sqlite"),
        )
        .unwrap();
        // Plant conflicting file at v2/academy_read.sqlite -> 1st file restores, 2nd hits EEXIST.
        fs::write(bed.v2_dir.join("academy_read.sqlite"), &conflict_bytes).unwrap();

        let res = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH);
        assert_eq!(refusal_code(&res), "retire_recovery_split_state");
        // Restored file intact in v2/.
        assert_eq!(
            fs::read(bed.v2_dir.join("academy_memory.sqlite")).unwrap(),
            orig_mem
        );
        // Existing conflicting file in v2/ NOT overwritten.
        assert_eq!(
            fs::read(bed.v2_dir.join("academy_read.sqlite")).unwrap(),
            conflict_bytes
        );
        // Unrestored file STILL intact in quarantine (0 deletions, 0 overwrites).
        assert_eq!(
            fs::read(q_dir.join("academy_read.sqlite")).unwrap(),
            orig_read
        );
        assert!(!q_dir.join("academy_memory.sqlite").exists());
    }

    // Subcase 2b: Injected EIO after 1st file restored during Case C reverse-renameat.
    {
        let bed = RetireBed::new("split-eio");
        let orig_mem = fs::read(bed.v2_dir.join("academy_memory.sqlite")).unwrap();
        let orig_read = fs::read(bed.v2_dir.join("academy_read.sqlite")).unwrap();

        let q_dir = bed.v2_dir.join(".retire-quarantine-split-eio");
        fs::create_dir(&q_dir).unwrap();
        fs::set_permissions(&q_dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::rename(
            bed.v2_dir.join("academy_memory.sqlite"),
            q_dir.join("academy_memory.sqlite"),
        )
        .unwrap();
        fs::rename(
            bed.v2_dir.join("academy_read.sqlite"),
            q_dir.join("academy_read.sqlite"),
        )
        .unwrap();

        __set_retire_fault_hook(Some(RetireFault::RecoveryReverseRenameFailAfter {
            after: 1,
            errno: rustix::io::Errno::IO.raw_os_error(),
        }));
        let res = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH);
        __set_retire_fault_hook(None);
        assert_eq!(refusal_code(&res), "retire_recovery_split_state");
        // Restored file byte-for-byte intact in v2/.
        assert_eq!(
            fs::read(bed.v2_dir.join("academy_memory.sqlite")).unwrap(),
            orig_mem
        );
        // Unrestored file byte-for-byte intact in quarantine (0 deletions).
        assert_eq!(
            fs::read(q_dir.join("academy_read.sqlite")).unwrap(),
            orig_read
        );
        assert!(!bed.v2_dir.join("academy_read.sqlite").exists());
    }
}

#[test]
fn retire_fixture3_case_a_mid_phase4_eio_and_recovery() {
    let bed = RetireBed::new("case-a");

    // Inject EIO on 2nd unlink in Phase 4 AFTER COMMITTED is durably written+fsynced.
    __set_retire_fault_hook(Some(RetireFault::Phase4UnlinkFailAfter(1)));
    let err = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH);
    __set_retire_fault_hook(None);
    assert!(err.is_err());

    // Quarantine directory must still exist with COMMITTED and remaining file(s).
    let q_dirs: Vec<String> = sorted_entries(&bed.v2_dir)
        .into_iter()
        .filter(|n| n.starts_with(".retire-quarantine-"))
        .collect();
    assert_eq!(q_dirs.len(), 1, "{q_dirs:?}");
    let q_path = bed.v2_dir.join(&q_dirs[0]);
    assert!(q_path.join("COMMITTED").is_file());
    assert!(q_path.join("academy_read.sqlite").is_file());

    // Next run's Phase 1 Case A startup recovery completes unlinks -> COMMITTED -> rmdir.
    let ans = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH).unwrap();
    let Answer::Plain(body) = ans else {
        panic!("expected plain answer");
    };
    assert_eq!(body["status"], "ok");
    assert_eq!(body["already_retired"], true);
    assert_eq!(body["recovered"][0]["case"], "A_committed_cleaned");
    assert!(!q_path.exists());
}

#[test]
fn retire_fixture4_case_b_empty_quarantine_dir_removed() {
    let bed = RetireBed::new("case-b");
    let empty_q = bed.v2_dir.join(".retire-quarantine-empty-dir");
    fs::create_dir(&empty_q).unwrap();
    fs::set_permissions(&empty_q, fs::Permissions::from_mode(0o700)).unwrap();

    let ans = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH).unwrap();
    let Answer::Plain(body) = ans else {
        panic!("expected plain answer");
    };
    assert_eq!(body["status"], "ok");
    assert_eq!(body["recovered"][0]["case"], "B_empty_removed");
    assert!(!empty_q.exists());
}

#[test]
fn retire_negative_pre_gate_and_bad_shim_and_bad_academy_mode() {
    let bed = RetireBed::new("neg-gate-shim");
    let orig_mem = fs::read(bed.v2_dir.join("academy_memory.sqlite")).unwrap();

    // 1. Pre-gate OS clock refused.
    let res = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH - 1);
    assert_eq!(refusal_code(&res), "retire_gate_not_reached");

    // 2. CLI refuses --now on backup retire-stale-v2.
    let cli_args: Vec<String> = [
        "--now",
        "2000000000",
        "backup",
        "retire-stale-v2",
        "--tier2-dir",
        bed.tier2_dir.to_str().unwrap(),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let out = ont::run(&cli_args, &b""[..], 0, 0);
    assert_eq!(out.code, 2);
    let v: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(v["code"], "invalid_argument");

    // 3. Bad academy_dir mode (0755 instead of 0700).
    fs::set_permissions(&bed.academy_dir, fs::Permissions::from_mode(0o755)).unwrap();
    let res = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH);
    assert_eq!(refusal_code(&res), "academy_dir_invalid");
    fs::set_permissions(&bed.academy_dir, fs::Permissions::from_mode(0o700)).unwrap();

    // 4. Bad shim: targets v2_dir instead of academy_dir.
    fs::write(
        &bed.shim_path,
        format!(
            "#!/usr/bin/env bash\nexec ont --sql-store \"{}\" \"$@\"\n",
            bed.v2_dir.display()
        ),
    )
    .unwrap();
    let res = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH);
    assert_eq!(refusal_code(&res), "shim_verification_failed");

    // 5. Bad shim: symlink.
    let sym_shim = bed._temp.0.join("sym-shim");
    std::os::unix::fs::symlink(&bed.shim_path, &sym_shim).unwrap();
    let mut bad_args = bed.args();
    bad_args.shim = Some(sym_shim);
    let res = __retire_stale_v2_with_os_now(&bad_args, None, ACADEMY_PRUNE_GATE_EPOCH);
    assert_eq!(refusal_code(&res), "shim_verification_failed");

    // Nothing in v2 was touched.
    assert_eq!(
        fs::read(bed.v2_dir.join("academy_memory.sqlite")).unwrap(),
        orig_mem
    );
}

#[test]
fn retire_negative_hardlink_open_fd_wrlck_mutation_and_divergent_row() {
    // 1. Hard link (st_nlink > 1) rejected with store_path_is_hardlinked.
    {
        let bed = RetireBed::new("neg-hardlink");
        let hard = bed._temp.0.join("hard-mem.sqlite");
        fs::hard_link(bed.v2_dir.join("academy_memory.sqlite"), &hard).unwrap();
        let res = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH);
        assert_eq!(refusal_code(&res), "store_path_is_hardlinked");
        assert!(bed.v2_dir.join("academy_memory.sqlite").is_file());
    }

    // 2. Post-rename open fd detected by /proc/*/fd (st_dev, st_ino) scan -> rollback, 0 deletions.
    {
        let bed = RetireBed::new("neg-open-fd");
        let orig_mem = fs::read(bed.v2_dir.join("academy_memory.sqlite")).unwrap();
        let _open_handle = fs::File::open(bed.v2_dir.join("academy_memory.sqlite")).unwrap();
        let res = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH);
        assert_eq!(refusal_code(&res), "stale_file_in_use");
        assert_eq!(
            fs::read(bed.v2_dir.join("academy_memory.sqlite")).unwrap(),
            orig_mem
        );
        assert!(
            !sorted_entries(&bed.v2_dir)
                .iter()
                .any(|n| n.starts_with(".retire-quarantine-"))
        );
    }

    // 3. Post-rename POSIX fcntl(F_SETLK, F_WRLCK) probe detects cross-process lock.
    {
        let bed = RetireBed::new("neg-wrlck");
        let target = bed.v2_dir.join("academy_memory.sqlite");
        let mut child = Command::new("python3")
            .args([
                "-I",
                "-c",
                "import fcntl, sys, time\nf = open(sys.argv[1], 'r+b')\nfcntl.lockf(f, fcntl.LOCK_EX | fcntl.LOCK_NB)\nsys.stdout.write('LOCKED\\n')\nsys.stdout.flush()\ntime.sleep(30)\n",
                target.to_str().unwrap(),
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        use std::io::BufRead;
        let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
        reader.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "LOCKED");

        // Direct F_SETLK F_WRLCK probe must fail with stale_file_locked.
        let probe_err = __probe_wrlck_file(&target).unwrap_err();
        match probe_err {
            Failure::Refused(r) => assert_eq!(r.code, "stale_file_locked"),
            other => panic!("expected stale_file_locked, got {other:?}"),
        }
        // Full retire-stale-v2 must also roll back with 0 deletions.
        let res = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH);
        assert!(res.is_err());
        assert!(target.is_file());

        let _ = child.kill();
        let _ = child.wait();
    }

    // 4. Mid-Phase-3 mutation caught by re-verify (dev, ino, nlink, sha256) -> rollback, 0 deletions.
    {
        let bed = RetireBed::new("neg-mutation");
        __set_retire_fault_hook(Some(RetireFault::Phase3BeforeReverify(Box::new(
            |q_path| {
                use std::io::Write;
                let mut f = fs::OpenOptions::new()
                    .append(true)
                    .open(q_path.join("academy_memory.sqlite"))
                    .unwrap();
                f.write_all(b"tamper").unwrap();
            },
        ))));
        let res = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH);
        __set_retire_fault_hook(None);
        assert_eq!(refusal_code(&res), "stale_pin_mismatch");
        assert!(bed.v2_dir.join("academy_memory.sqlite").is_file());
        assert!(bed.v2_dir.join("academy_read.sqlite").is_file());
    }

    // 5. Divergent row in stale DB fails containment -> rollback, 0 deletions.
    {
        let bed = RetireBed::new("neg-divergent");
        {
            let mut v2_store = Store::open(&bed.v2_dir).unwrap();
            seed_domain_rows(
                &mut v2_store,
                "academy_memory",
                "note",
                "divergent-only-in-v2",
                "orphan",
                9999,
            );
        }
        // Checkpoint WAL cleanly so failure is specifically containment, not uncheckpointed WAL.
        let conn = rusqlite::Connection::open(bed.v2_dir.join("academy_memory.sqlite")).unwrap();
        let _: (i64, i64, i64) = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        drop(conn);

        let res = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH);
        assert_eq!(refusal_code(&res), "stale_containment_failed");
        assert!(bed.v2_dir.join("academy_memory.sqlite").is_file());
        assert!(bed.v2_dir.join("academy_read.sqlite").is_file());
    }

    // 6. Tier-2 restore mismatch fails Phase 3 -> rollback, 0 deletions.
    {
        let bed = RetireBed::new("neg-tier2-mismatch");
        {
            let mut auth_store = Store::open(&bed.academy_dir).unwrap();
            seed_domain_rows(
                &mut auth_store,
                "academy_read",
                "view_item",
                "extra-not-in-tier2",
                "newer",
                5555,
            );
        }
        let res = __retire_stale_v2_with_os_now(&bed.args(), None, ACADEMY_PRUNE_GATE_EPOCH);
        assert_eq!(refusal_code(&res), "tier2_restore_mismatch");
        assert!(bed.v2_dir.join("academy_memory.sqlite").is_file());
        assert!(bed.v2_dir.join("academy_read.sqlite").is_file());
    }
}
