//! Consumer tests for `work@56`: `work::check_suppression_window`, `work::pace_check`,
//! and `lead::pool_daily_share`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::host::{Answer, Reply, System};
use ap::{lead, work};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

struct Fake {
    fns: BTreeMap<String, Value>,
    refuse: Option<(String, String)>,
    calls: Vec<(String, Vec<String>)>,
}

impl Fake {
    fn new() -> Self {
        Self {
            fns: BTreeMap::new(),
            refuse: None,
            calls: vec![],
        }
    }
}

impl System for Fake {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn wall(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_700_000)
    }
    fn environment(&self) -> Vec<(String, String)> {
        vec![]
    }
    fn policy_file(&self) -> Option<PathBuf> {
        None
    }
    fn read(&self, _path: &str) -> std::io::Result<Vec<u8>> {
        Err(std::io::Error::from(std::io::ErrorKind::NotFound))
    }
    fn cwd(&self) -> std::io::Result<PathBuf> {
        Ok(PathBuf::from("/tmp"))
    }
    fn call(&mut self, program: &str, args: &[String], _input: &Value, _timeout_ms: u64) -> Answer {
        self.calls.push((program.to_owned(), args.to_vec()));
        if args.len() >= 2 && args[0] == "fn" {
            let name = &args[1];
            if let Some((fn_name, code)) = &self.refuse
                && fn_name == name
            {
                let v = json!({"status": "refused", "code": code});
                let bytes = serde_json::to_vec(&v).unwrap();
                return Ok(Reply {
                    success: false,
                    exit: Some(2),
                    stdout: bytes.clone(),
                    bytes,
                });
            }
            if let Some(ans) = self.fns.get(name) {
                let v = json!({"function": name, "domain": "work", "answer": ans, "elapsed_ms": 1});
                let bytes = serde_json::to_vec(&v).unwrap();
                return Ok(Reply {
                    success: true,
                    exit: Some(0),
                    stdout: bytes.clone(),
                    bytes,
                });
            }
        }
        let v = json!({"status": "refused", "code": "unknown_function"});
        let bytes = serde_json::to_vec(&v).unwrap();
        Ok(Reply {
            success: false,
            exit: Some(2),
            stdout: bytes.clone(),
            bytes,
        })
    }
}

#[test]
fn suppression_window_enforces_72h_cap() {
    // Valid windows: 1s and exact 72h.
    assert!(work::check_suppression_window("2026-12-19T10:00:00Z", "2026-12-19T10:00:01Z").is_ok());
    assert!(work::check_suppression_window("2026-12-19T10:00:00Z", "2026-12-22T10:00:00Z").is_ok());
    // Refused: 72h + 1s, zero-length, reversed, invalid calendar date, malformed string.
    assert!(
        work::check_suppression_window("2026-12-19T10:00:00Z", "2026-12-22T10:00:01Z").is_err()
    );
    assert!(
        work::check_suppression_window("2026-12-19T10:00:00Z", "2026-12-19T10:00:00Z").is_err()
    );
    assert!(
        work::check_suppression_window("2026-12-19T10:00:01Z", "2026-12-19T10:00:00Z").is_err()
    );
    assert!(
        work::check_suppression_window("2026-02-29T10:00:00Z", "2026-02-29T11:00:00Z").is_err()
    );
    assert!(work::check_suppression_window("bad", "2026-12-19T11:00:00Z").is_err());
}

#[test]
fn pace_check_handles_allow_brake_and_pre56_store() {
    let mut f = Fake::new();
    // Pre-56 store returning unknown_function fails open cleanly.
    assert_eq!(
        work::pace_check(&mut f, None, "quota-agy", None, None, Some("u-1"), 1, 4).unwrap(),
        None
    );

    // Active suppression returns start_allowed=false.
    f.fns.insert(
        "sql_pace".into(),
        json!([{"start_allowed": false, "in_flight_max": 0, "reason": "suppressed:pool:pause", "until": "2026-12-20T00:00:00Z"}]),
    );
    assert_eq!(
        work::pace_check(
            &mut f,
            None,
            "quota-agy",
            Some("i-1"),
            None,
            Some("u-1"),
            1,
            4
        )
        .unwrap(),
        Some((
            false,
            0,
            "suppressed:pool:pause".into(),
            "2026-12-20T00:00:00Z".into()
        ))
    );

    // Normal allow returns start_allowed=true and cap.
    f.fns.insert(
        "sql_pace".into(),
        json!([{"start_allowed": true, "in_flight_max": 4, "reason": "ok", "until": ""}]),
    );
    assert_eq!(
        work::pace_check(&mut f, None, "quota-agy", None, None, None, 1, 4).unwrap(),
        Some((true, 4, "ok".into(), "".into()))
    );
}

#[test]
fn lead_pool_daily_share_returns_rows_or_none() {
    let mut f = Fake::new();
    assert_eq!(lead::pool_daily_share(&mut f, None, None), None);
    let rows = json!([{"pool": "quota-agy", "daily_share_pct": 13, "days_left": 6}]);
    f.fns.insert("sql_pool_daily_share".into(), rows.clone());
    assert_eq!(
        lead::pool_daily_share(&mut f, None, Some("agy")),
        Some(rows)
    );
}
