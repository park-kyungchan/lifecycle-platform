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

    // Non-unreachable failures remain failed and do not clear offline_since_epoch.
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
    assert_eq!(pc_entry.offline_since_epoch, Some(1000));
}
