#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration test fails by panicking"
)]
use ap::check::AvailabilityClass;
use ap::deliver::{SpokeStateEntry, evaluate_spoke_pass, spoke_policy_for, update_spoke_verdicts};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

fn scratch_dir(label: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "ap-deliver-spoke-avail-{label}-{}-{n}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

// spec: specs/ap/deliver.md#R48
// spec: specs/ap/check.md#R16
#[test]
fn intermittent_spoke_persists_state_defers_under_72h_and_fails_at_72h() {
    let state_dir = scratch_dir("intermittent");
    let state_file = state_dir.join("spoke-state.json");
    let policy = json!({
        "hosts": {
            "pc": {
                "ssh": "apcheck@ap-checks",
                "work": "/home/apcheck/work/ap-checks",
                "busy_load": 1.0,
                "availability_class": "intermittent",
                "staleness_slo_hours": 72
            }
        }
    });
    let t0: u64 = 1_766_000_000;
    let rec_unreach = json!({
        "pc": {"result": "unreachable", "code": "pc_unreachable"}
    });

    // First unreachable sets offline_since_epoch and defers offline.
    let v0 = update_spoke_verdicts(
        &rec_unreach,
        Some(&policy),
        &state_dir,
        t0,
        "2026-12-17T00:00:00Z",
        true,
    );
    assert_eq!(
        v0["pc"],
        ("expected_offline", "deferred_offline".to_owned())
    );
    let saved0: Value = serde_json::from_slice(&fs::read(&state_file).unwrap()).unwrap();
    assert_eq!(saved0["pc"]["offline_since_epoch"], t0);

    // At 71h 59m 59s, still deferred_offline and original offline_since_epoch preserved.
    let v1 = update_spoke_verdicts(
        &rec_unreach,
        Some(&policy),
        &state_dir,
        t0 + 72 * 3_600 - 1,
        "2026-12-19T23:59:59Z",
        true,
    );
    assert_eq!(
        v1["pc"],
        ("expected_offline", "deferred_offline".to_owned())
    );
    let saved1: Value = serde_json::from_slice(&fs::read(&state_file).unwrap()).unwrap();
    assert_eq!(saved1["pc"]["offline_since_epoch"], t0);

    // At exactly 72h, transitions to failed + stale_offline.
    let v2 = update_spoke_verdicts(
        &rec_unreach,
        Some(&policy),
        &state_dir,
        t0 + 72 * 3_600,
        "2026-12-20T00:00:00Z",
        true,
    );
    assert_eq!(v2["pc"], ("failed", "stale_offline".to_owned()));

    // Recovery (installed or same) clears offline_since_epoch and updates last_seen_ok_at.
    let rec_ok = json!({
        "pc": {"result": "same", "code": "same"}
    });
    let v3 = update_spoke_verdicts(
        &rec_ok,
        Some(&policy),
        &state_dir,
        t0 + 73 * 3_600,
        "2026-12-20T01:00:00Z",
        true,
    );
    assert_eq!(v3["pc"], ("ok", "same".to_owned()));
    let saved3: Value = serde_json::from_slice(&fs::read(&state_file).unwrap()).unwrap();
    assert_eq!(saved3["pc"]["offline_since_epoch"], Value::Null);
    assert_eq!(saved3["pc"]["last_seen_ok_at"], "2026-12-20T01:00:00Z");

    // Next unreachable starts a fresh 72h window.
    let v4 = update_spoke_verdicts(
        &rec_unreach,
        Some(&policy),
        &state_dir,
        t0 + 74 * 3_600,
        "2026-12-20T02:00:00Z",
        true,
    );
    assert_eq!(
        v4["pc"],
        ("expected_offline", "deferred_offline".to_owned())
    );
    let saved4: Value = serde_json::from_slice(&fs::read(&state_file).unwrap()).unwrap();
    assert_eq!(saved4["pc"]["offline_since_epoch"], t0 + 74 * 3_600);

    let _ = fs::remove_dir_all(&state_dir);
}

// spec: specs/ap/deliver.md#R48
// spec: specs/ap/check.md#R16
#[test]
fn always_on_never_maps_to_expected_offline_and_on_demand_cloud_stays_expected_offline() {
    let policy_always_on = json!({
        "hosts": {
            "pc": {
                "ssh": "apcheck@ap-checks",
                "work": "/home/apcheck/work/ap-checks",
                "busy_load": 1.0,
                "availability_class": "always_on",
                "staleness_slo_hours": 1
            },
            "cloud": {
                "ssh": "apcheck@gce-checks",
                "work": "/home/apcheck/work/ap-checks",
                "busy_load": 1.0,
                "availability_class": "on_demand",
                "start": {
                    "project": "proj-1",
                    "zone": "asia-northeast3-a",
                    "instance": "gce-checks"
                }
            }
        }
    });
    assert_eq!(
        spoke_policy_for(Some(&policy_always_on), "pc"),
        (AvailabilityClass::AlwaysOn, 1)
    );
    assert_eq!(
        spoke_policy_for(Some(&policy_always_on), "cloud"),
        (AvailabilityClass::OnDemand, 72)
    );
    assert_eq!(
        spoke_policy_for(None, "pc"),
        (AvailabilityClass::Intermittent, 72)
    );
    assert_eq!(
        spoke_policy_for(None, "pc_stage"),
        (AvailabilityClass::Intermittent, 72)
    );
    assert_eq!(
        spoke_policy_for(None, "cloud"),
        (AvailabilityClass::OnDemand, 72)
    );

    let mut entry = SpokeStateEntry::default();
    assert_eq!(
        evaluate_spoke_pass(
            "unreachable",
            "pc_unreachable",
            AvailabilityClass::AlwaysOn,
            1,
            &mut entry,
            100,
            "2026-12-20T00:00:00Z"
        ),
        ("failed", "pc_unreachable".to_owned())
    );
    assert_eq!(
        evaluate_spoke_pass(
            "unreachable",
            "cloud_unreachable",
            AvailabilityClass::OnDemand,
            72,
            &mut entry,
            100,
            "2026-12-20T00:00:00Z"
        ),
        ("expected_offline", "cloud_unreachable".to_owned())
    );

    // Custom staleness_slo_hours=1 fails at +3600s for intermittent spoke.
    let mut pc_entry = SpokeStateEntry::default();
    assert_eq!(
        evaluate_spoke_pass(
            "unreachable",
            "pc_unreachable",
            AvailabilityClass::Intermittent,
            1,
            &mut pc_entry,
            1000,
            "2026-12-20T00:00:00Z"
        ),
        ("expected_offline", "deferred_offline".to_owned())
    );
    assert_eq!(
        evaluate_spoke_pass(
            "unreachable",
            "pc_unreachable",
            AvailabilityClass::Intermittent,
            1,
            &mut pc_entry,
            4600,
            "2026-12-20T01:00:00Z"
        ),
        ("failed", "stale_offline".to_owned())
    );

    // Post-probe non-unreachable failures clear offline_since_epoch while keeping
    // member_result = "failed".
    assert_eq!(
        evaluate_spoke_pass(
            "failed",
            "pc_push_failed",
            AvailabilityClass::Intermittent,
            72,
            &mut pc_entry,
            4700,
            "2026-12-20T01:01:40Z"
        ),
        ("failed", "pc_push_failed".to_owned())
    );
    assert_eq!(pc_entry.offline_since_epoch, None);

    // 71h offline -> reachable not_accepted failure -> 2h offline starts a fresh offline window
    // (deferred_offline, NOT stale_offline).
    let mut window = SpokeStateEntry::default();
    let w0: u64 = 1_766_100_000;
    assert_eq!(
        evaluate_spoke_pass(
            "unreachable",
            "pc_unreachable",
            AvailabilityClass::Intermittent,
            72,
            &mut window,
            w0,
            "2026-12-18T00:00:00Z"
        ),
        ("expected_offline", "deferred_offline".to_owned())
    );
    assert_eq!(
        evaluate_spoke_pass(
            "unreachable",
            "pc_unreachable",
            AvailabilityClass::Intermittent,
            72,
            &mut window,
            w0 + 71 * 3_600,
            "2026-12-20T23:00:00Z"
        ),
        ("expected_offline", "deferred_offline".to_owned())
    );
    assert_eq!(window.offline_since_epoch, Some(w0));
    assert_eq!(
        evaluate_spoke_pass(
            "not_accepted",
            "not_accepted",
            AvailabilityClass::Intermittent,
            72,
            &mut window,
            w0 + 71 * 3_600 + 60,
            "2026-12-20T23:01:00Z"
        ),
        ("failed", "not_accepted".to_owned())
    );
    assert_eq!(window.offline_since_epoch, None);
    let fresh_start = w0 + 73 * 3_600 + 60;
    assert_eq!(
        evaluate_spoke_pass(
            "unreachable",
            "pc_unreachable",
            AvailabilityClass::Intermittent,
            72,
            &mut window,
            fresh_start,
            "2026-12-21T01:01:00Z"
        ),
        ("expected_offline", "deferred_offline".to_owned())
    );
    assert_eq!(window.offline_since_epoch, Some(fresh_start));

    // Pre-probe local outcomes (held, suppressed, engine_unreadable) NEVER probed the spoke and
    // must preserve offline_since_epoch untouched: 71h offline -> held -> 2h offline -> stale_offline.
    let mut held_window = SpokeStateEntry {
        offline_since_epoch: Some(w0),
        last_seen_ok_at: None,
    };
    assert_eq!(
        evaluate_spoke_pass(
            "held",
            "pc_held",
            AvailabilityClass::Intermittent,
            72,
            &mut held_window,
            w0 + 71 * 3_600,
            "2026-12-20T23:00:00Z"
        ),
        ("skipped", "pc_held".to_owned())
    );
    assert_eq!(held_window.offline_since_epoch, Some(w0));
    assert_eq!(
        evaluate_spoke_pass(
            "unreachable",
            "pc_unreachable",
            AvailabilityClass::Intermittent,
            72,
            &mut held_window,
            w0 + 73 * 3_600,
            "2026-12-21T01:00:00Z"
        ),
        ("failed", "stale_offline".to_owned())
    );
    assert_eq!(held_window.offline_since_epoch, Some(w0));

    // Pre-probe local outcomes (held, engine_unreadable) preserve offline_since_epoch.
    // Post-probe suppressed outcomes (attempt_exists and other codes) occur AFTER pc_probe_with
    // succeeded, so they clear offline_since_epoch.
    let mut preprobe_window = SpokeStateEntry {
        offline_since_epoch: Some(fresh_start),
        last_seen_ok_at: None,
    };
    assert_eq!(
        evaluate_spoke_pass(
            "failed",
            "engine_unreadable",
            AvailabilityClass::Intermittent,
            72,
            &mut preprobe_window,
            fresh_start + 60,
            "2026-12-21T01:02:00Z"
        ),
        ("failed", "engine_unreadable".to_owned())
    );
    assert_eq!(preprobe_window.offline_since_epoch, Some(fresh_start));

    assert_eq!(
        evaluate_spoke_pass(
            "suppressed",
            "attempt_exists",
            AvailabilityClass::Intermittent,
            72,
            &mut preprobe_window,
            fresh_start + 120,
            "2026-12-21T01:03:00Z"
        ),
        ("skipped", "attempt_exists".to_owned())
    );
    assert_eq!(preprobe_window.offline_since_epoch, None);

    preprobe_window.offline_since_epoch = Some(fresh_start);
    assert_eq!(
        evaluate_spoke_pass(
            "suppressed",
            "held_by_rollback",
            AvailabilityClass::Intermittent,
            72,
            &mut preprobe_window,
            fresh_start + 180,
            "2026-12-21T01:04:00Z"
        ),
        ("failed", "held_by_rollback".to_owned())
    );
    assert_eq!(preprobe_window.offline_since_epoch, None);
}

// spec: specs/ap/deliver.md#R48
// spec: specs/ap/check.md#R16
#[test]
fn post_probe_suppressed_resets_intermittent_offline_window() {
    let t0: u64 = 1_766_300_000;
    for (scode, want_verdict) in [
        ("attempt_exists", "skipped"),
        ("held_by_rollback", "failed"),
        ("attempts_exhausted", "failed"),
    ] {
        let mut entry = SpokeStateEntry::default();
        assert_eq!(
            evaluate_spoke_pass(
                "unreachable",
                "pc_unreachable",
                AvailabilityClass::Intermittent,
                72,
                &mut entry,
                t0,
                "2026-12-18T00:00:00Z"
            ),
            ("expected_offline", "deferred_offline".to_owned())
        );
        assert_eq!(entry.offline_since_epoch, Some(t0));
        // 71h offline -> suppressed (pc_probe_with succeeded) -> clears offline_since_epoch.
        assert_eq!(
            evaluate_spoke_pass(
                "suppressed",
                scode,
                AvailabilityClass::Intermittent,
                72,
                &mut entry,
                t0 + 71 * 3_600,
                "2026-12-20T23:00:00Z"
            ),
            (want_verdict, scode.to_owned())
        );
        assert_eq!(entry.offline_since_epoch, None, "scode={scode}");
        // Next unreachable 2h later starts a fresh window (deferred_offline, not stale_offline).
        let fresh = t0 + 73 * 3_600;
        assert_eq!(
            evaluate_spoke_pass(
                "unreachable",
                "pc_unreachable",
                AvailabilityClass::Intermittent,
                72,
                &mut entry,
                fresh,
                "2026-12-21T01:00:00Z"
            ),
            ("expected_offline", "deferred_offline".to_owned())
        );
        assert_eq!(entry.offline_since_epoch, Some(fresh));
    }
}

// spec: specs/ap/deliver.md#R48
// spec: specs/ap/check.md#R16
#[test]
fn spoke_state_corrupt_unreadable_and_unwritable_fail_closed() {
    use std::os::unix::fs::PermissionsExt;
    let rec_unreach = json!({
        "pc": {"result": "unreachable", "code": "pc_unreachable"}
    });
    let t0: u64 = 1_766_200_000;

    // 1. Corrupt JSON fails closed with spoke_state_unreadable and is not overwritten.
    let dir_corrupt = scratch_dir("corrupt");
    let file_corrupt = dir_corrupt.join("spoke-state.json");
    fs::write(&file_corrupt, "{not-valid-json").unwrap();
    let v_corrupt = update_spoke_verdicts(
        &rec_unreach,
        None,
        &dir_corrupt,
        t0,
        "2026-12-19T00:00:00Z",
        true,
    );
    assert_eq!(
        v_corrupt["pc"],
        ("failed", "spoke_state_unreadable".to_owned())
    );
    assert_eq!(
        fs::read_to_string(&file_corrupt).unwrap(),
        "{not-valid-json"
    );
    let _ = fs::remove_dir_all(&dir_corrupt);

    // 2. Invalid field type fails closed with spoke_state_unreadable.
    let dir_bad_shape = scratch_dir("bad-shape");
    fs::write(
        dir_bad_shape.join("spoke-state.json"),
        r#"{"pc":{"offline_since_epoch":"not-a-number"}}"#,
    )
    .unwrap();
    let v_shape = update_spoke_verdicts(
        &rec_unreach,
        None,
        &dir_bad_shape,
        t0,
        "2026-12-19T00:00:00Z",
        true,
    );
    assert_eq!(
        v_shape["pc"],
        ("failed", "spoke_state_unreadable".to_owned())
    );
    let _ = fs::remove_dir_all(&dir_bad_shape);

    // 3. spoke-state.json as a directory (IsADirectory even as root) fails closed.
    let dir_is_dir = scratch_dir("state-is-dir");
    fs::create_dir(dir_is_dir.join("spoke-state.json")).unwrap();
    let v_is_dir = update_spoke_verdicts(
        &rec_unreach,
        None,
        &dir_is_dir,
        t0,
        "2026-12-19T00:00:00Z",
        true,
    );
    assert_eq!(
        v_is_dir["pc"],
        ("failed", "spoke_state_unreadable".to_owned())
    );
    let _ = fs::remove_dir_all(&dir_is_dir);

    // 4. state_dir as a regular file (NotADirectory even as root) fails closed.
    let parent = scratch_dir("state-dir-is-file");
    let not_a_dir = parent.join("not-a-dir");
    fs::write(&not_a_dir, b"file").unwrap();
    let v_not_dir = update_spoke_verdicts(
        &rec_unreach,
        None,
        &not_a_dir,
        t0,
        "2026-12-19T00:00:00Z",
        true,
    );
    assert_eq!(
        v_not_dir["pc"],
        ("failed", "spoke_state_unreadable".to_owned())
    );
    let _ = fs::remove_dir_all(&parent);

    // 5. Read-only state_dir fails closed with spoke_state_unwritable when OS enforces mode 0555.
    let dir_ro = scratch_dir("readonly");
    fs::set_permissions(&dir_ro, fs::Permissions::from_mode(0o555)).unwrap();
    let writes_blocked = fs::write(dir_ro.join(".probe"), b"x").is_err();
    if writes_blocked {
        let v_ro = update_spoke_verdicts(
            &rec_unreach,
            None,
            &dir_ro,
            t0,
            "2026-12-19T00:00:00Z",
            true,
        );
        assert_eq!(v_ro["pc"], ("failed", "spoke_state_unwritable".to_owned()));
    }
    fs::set_permissions(&dir_ro, fs::Permissions::from_mode(0o755)).unwrap();
    let _ = fs::remove_dir_all(&dir_ro);
}
