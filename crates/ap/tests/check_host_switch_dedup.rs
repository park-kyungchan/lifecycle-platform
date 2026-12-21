#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration test fails by panicking"
)]
use ap::check::{
    emit_host_switch_in, load_host_switch_latch, mint_host_switch_transition_id,
    record_host_switch_pc_recovery,
};
use ap::orchestrate::{Orchestrator, default_check_host_switch_rule};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

fn scratch_dir(label: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "ap-check-host-switch-dedup-{label}-{}-{n}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

// spec: specs/ap/check.md#R4
#[test]
fn host_switch_dedup_mints_deterministic_id_suppresses_repeats_and_resets_on_pc_recovery() {
    let dir = scratch_dir("lifecycle");
    let orch = Orchestrator::new(&dir);
    let rule = default_check_host_switch_rule();
    assert_eq!(rule.name, "check-host-switch-notify");
    assert_eq!(rule.cooldown_seconds, 0);
    orch.upsert_rule(rule).unwrap();

    // First pc -> cloud transition emits deterministic hsw-<epoch>-<host>-<reason>.
    let t1 = UNIX_EPOCH + Duration::from_secs(1_766_275_200);
    let expected1 = mint_host_switch_transition_id(1_766_275_200, "cloud", "pc_unreachable");
    assert_eq!(expected1, "hsw-1766275200-cloud-pc_unreachable");
    let emitted1 = emit_host_switch_in(&dir, t1, "pc_unreachable", "cloud").unwrap();
    assert_eq!(emitted1.as_deref(), Some(expected1.as_str()));

    let latch1 = load_host_switch_latch(&dir);
    assert_eq!(latch1.active_host.as_deref(), Some("cloud"));
    assert_eq!(
        latch1.notified_transition_id.as_deref(),
        Some(expected1.as_str())
    );

    // Steady-state repeat during same outage is suppressed (even at a later timestamp).
    let t2 = UNIX_EPOCH + Duration::from_secs(1_766_275_500);
    let emitted2 = emit_host_switch_in(&dir, t2, "pc_unreachable", "cloud").unwrap();
    assert_eq!(emitted2, None);

    let tick1 = orch.tick(t2).unwrap();
    assert_eq!(tick1.events_processed, 1);
    assert_eq!(tick1.rules_fired, 1);

    // PC recovery resets active_host = "pc" and clears notified_transition_id.
    record_host_switch_pc_recovery(&dir);
    let latch_pc = load_host_switch_latch(&dir);
    assert_eq!(latch_pc.active_host.as_deref(), Some("pc"));
    assert_eq!(latch_pc.notified_transition_id, None);

    // Next outage immediately emits a fresh deterministic transition_id (zero cooldown).
    let t3 = UNIX_EPOCH + Duration::from_secs(1_766_275_600);
    let expected3 = "hsw-1766275600-cloud-pc_unreachable";
    let emitted3 = emit_host_switch_in(&dir, t3, "pc_unreachable", "cloud").unwrap();
    assert_eq!(emitted3.as_deref(), Some(expected3));

    let latch3 = load_host_switch_latch(&dir);
    assert_eq!(latch3.active_host.as_deref(), Some("cloud"));
    assert_eq!(latch3.notified_transition_id.as_deref(), Some(expected3));

    let tick2 = orch.tick(t3).unwrap();
    assert_eq!(tick2.events_processed, 1);
    assert_eq!(tick2.rules_fired, 1);

    let _ = fs::remove_dir_all(&dir);
}

// spec: specs/ap/check.md#R4
#[test]
fn host_switch_never_persists_notified_transition_id_when_emit_fails() {
    let dir = scratch_dir("emit-err");
    // Corrupt orchestrator state.json so emit_event returns Err.
    fs::write(dir.join("state.json"), "{not-valid-json").unwrap();

    let t1 = UNIX_EPOCH + Duration::from_secs(1_766_276_000);
    let res = emit_host_switch_in(&dir, t1, "pc_unreachable", "cloud");
    assert!(res.is_err(), "expected emit_event error, got {res:?}");

    let latch = load_host_switch_latch(&dir);
    assert_eq!(
        latch.notified_transition_id, None,
        "must not persist notified_transition_id on emit error"
    );
    assert!(!dir.join("host-switch-state.json").exists());

    // Once state.json is healthy, retry emits and persists notified_transition_id.
    fs::remove_file(dir.join("state.json")).unwrap();
    let res2 = emit_host_switch_in(&dir, t1, "pc_unreachable", "cloud").unwrap();
    let expected = "hsw-1766276000-cloud-pc_unreachable";
    assert_eq!(res2.as_deref(), Some(expected));
    let latch2 = load_host_switch_latch(&dir);
    assert_eq!(latch2.notified_transition_id.as_deref(), Some(expected));

    let _ = fs::remove_dir_all(&dir);
}
