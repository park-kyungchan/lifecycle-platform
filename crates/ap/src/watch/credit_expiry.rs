//! Offline expiring `credit_pool` watch check (no external network calls).
//!
//! Detects any `credit_pool` whose `expires_at` falls within 5 days (`EXPIRY_WINDOW_SECS`)
//! while `remaining_pct >= 20` (`MIN_REMAINING_PCT`).
use super::epoch;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Alert window before credit pool expiration (5 days in seconds).
pub const EXPIRY_WINDOW_SECS: u64 = 5 * 86_400;
/// Minimum remaining percentage that triggers an expiring-credit alert.
pub const MIN_REMAINING_PCT: i64 = 20;

/// One `credit_pool` head snapshot read from the local ontology store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreditPoolReading {
    pub key: String,
    pub provider: String,
    pub pool_kind: String,
    pub remaining_pct: Option<i64>,
    pub remaining_units: Option<String>,
    pub expires_at: Option<String>,
}

/// Deterministic expiring credit pool alert.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreditExpiryAlert {
    pub pool_key: String,
    pub provider: String,
    pub pool_kind: String,
    pub remaining_pct: i64,
    pub expires_at: String,
    pub seconds_remaining: u64,
    pub signature: String,
    pub severity: String,
    pub summary: String,
    pub evidence: String,
}

/// Pure offline detector: flags every `credit_pool` expiring within 5 days with `remaining_pct >= 20`.
pub fn detect_expiring_pools(pools: &[CreditPoolReading], now: u64) -> Vec<CreditExpiryAlert> {
    let mut alerts = Vec::new();
    for pool in pools {
        let Some(pct) = pool.remaining_pct.filter(|p| *p >= MIN_REMAINING_PCT) else {
            continue;
        };
        let Some(exp_str) = pool.expires_at.as_deref() else {
            continue;
        };
        let Some(exp_ts) = epoch(exp_str) else {
            continue;
        };
        if exp_ts < now {
            continue;
        }
        let remaining = exp_ts.saturating_sub(now);
        if remaining > EXPIRY_WINDOW_SECS {
            continue;
        }
        let hours = remaining / 3_600;
        let signature = format!("credit expiry {}", pool.key);
        let what = format!(
            "{} ({}) has {}% remaining and expires at {} (~{}h left)",
            pool.provider, pool.pool_kind, pct, exp_str, hours
        );
        let units = pool.remaining_units.as_deref().unwrap_or("-");
        let evidence = format!(
            "pool={}, provider={}, kind={}, remaining_pct={}, units={}, expires_at={}, seconds_remaining={}",
            pool.key, pool.provider, pool.pool_kind, pct, units, exp_str, remaining
        );
        alerts.push(CreditExpiryAlert {
            pool_key: pool.key.clone(),
            provider: pool.provider.clone(),
            pool_kind: pool.pool_kind.clone(),
            remaining_pct: pct,
            expires_at: exp_str.to_owned(),
            seconds_remaining: remaining,
            summary: format!("{signature}: {what}"),
            signature,
            severity: "act".to_owned(),
            evidence,
        });
    }
    alerts.sort_by(|a, b| {
        a.seconds_remaining
            .cmp(&b.seconds_remaining)
            .then_with(|| a.pool_key.cmp(&b.pool_key))
    });
    alerts
}

/// Convert expiring credit pool alerts into `ap watch` `Signal` entries.
#[cfg(test)]
pub(crate) fn credit_expiry_signals(pools: &[CreditPoolReading], now: u64) -> Vec<super::Signal> {
    detect_expiring_pools(pools, now)
        .into_iter()
        .map(|a| super::Signal {
            signature: a.signature,
            severity: super::Severity::Act,
            summary: a.summary,
            evidence: a.evidence,
            edge_triggered: false,
        })
        .collect()
}

/// Parse `credit_pool` objects from a standard `ont search` JSON response (`result.objects[]`).
pub fn parse_credit_pools_from_search(search_result: &Value) -> Vec<CreditPoolReading> {
    let Some(objects) = search_result["result"]["objects"]
        .as_array()
        .or_else(|| search_result["objects"].as_array())
    else {
        return Vec::new();
    };
    let mut pools = Vec::new();
    for obj in objects {
        let Some(key) = obj["id"]["native_key"].as_str() else {
            continue;
        };
        let fields = &obj["head"]["fields"];
        let Some(provider) = fields["provider"]["value"].as_str() else {
            continue;
        };
        let Some(pool_kind) = fields["pool_kind"]["value"].as_str() else {
            continue;
        };
        let remaining_pct = fields["remaining_pct"]["value"].as_i64();
        let remaining_units = fields["remaining_units"]["value"]
            .as_str()
            .map(str::to_owned);
        let expires_at = fields["expires_at"]["value"].as_str().map(str::to_owned);
        pools.push(CreditPoolReading {
            key: key.to_owned(),
            provider: provider.to_owned(),
            pool_kind: pool_kind.to_owned(),
            remaining_pct,
            remaining_units,
            expires_at,
        });
    }
    pools
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detects_pools_expiring_within_5_days_with_at_least_20_pct() {
        let now = epoch("2026-12-08T12:00:00Z").unwrap_or(0);
        let pools = vec![
            CreditPoolReading {
                key: "gcp-genai-monthly".into(),
                provider: "gcp".into(),
                pool_kind: "monthly_credit".into(),
                remaining_pct: Some(65),
                remaining_units: Some("100usd".into()),
                expires_at: Some("2026-12-11T12:00:00Z".into()),
            },
            CreditPoolReading {
                key: "boundary-exact-5d-20pct".into(),
                provider: "gcp".into(),
                pool_kind: "monthly_credit".into(),
                remaining_pct: Some(20),
                remaining_units: None,
                expires_at: Some("2026-12-13T12:00:00Z".into()),
            },
            CreditPoolReading {
                key: "too-low-pct".into(),
                provider: "gcp".into(),
                pool_kind: "monthly_credit".into(),
                remaining_pct: Some(19),
                remaining_units: None,
                expires_at: Some("2026-12-09T12:00:00Z".into()),
            },
            CreditPoolReading {
                key: "beyond-5-days".into(),
                provider: "gcp".into(),
                pool_kind: "monthly_credit".into(),
                remaining_pct: Some(80),
                remaining_units: None,
                expires_at: Some("2026-12-13T12:00:01Z".into()),
            },
            CreditPoolReading {
                key: "already-expired".into(),
                provider: "gcp".into(),
                pool_kind: "monthly_credit".into(),
                remaining_pct: Some(50),
                remaining_units: None,
                expires_at: Some("2026-12-08T11:59:59Z".into()),
            },
            CreditPoolReading {
                key: "no-expiry".into(),
                provider: "agy".into(),
                pool_kind: "rolling_5h".into(),
                remaining_pct: Some(90),
                remaining_units: None,
                expires_at: None,
            },
        ];

        let alerts = detect_expiring_pools(&pools, now);
        assert_eq!(alerts.len(), 2);
        assert_eq!(alerts[0].pool_key, "gcp-genai-monthly");
        assert_eq!(alerts[0].remaining_pct, 65);
        assert_eq!(alerts[0].signature, "credit expiry gcp-genai-monthly");
        assert_eq!(alerts[1].pool_key, "boundary-exact-5d-20pct");
        assert_eq!(alerts[1].remaining_pct, 20);

        let signals = credit_expiry_signals(&pools, now);
        assert_eq!(signals.len(), 2);
        assert_eq!(signals[0].severity, crate::watch::Severity::Act);
    }

    #[test]
    fn parses_search_response_and_detects_alert() {
        let now = epoch("2026-12-08T12:00:00Z").unwrap_or(0);
        let payload = json!({
            "status": "ok",
            "result": {
                "objects": [
                    {
                        "id": {"object_type": "credit_pool", "native_key": "colab-gpu-monthly"},
                        "head": {
                            "fields": {
                                "provider": {"value": "google-colab"},
                                "pool_kind": {"value": "gpu_unit"},
                                "remaining_pct": {"value": 45},
                                "remaining_units": {"value": "180u"},
                                "expires_at": {"value": "2026-12-10T00:00:00Z"}
                            }
                        }
                    }
                ]
            }
        });
        let pools = parse_credit_pools_from_search(&payload);
        assert_eq!(pools.len(), 1);
        let alerts = detect_expiring_pools(&pools, now);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].pool_key, "colab-gpu-monthly");
        assert!(alerts[0].evidence.contains("180u"));
    }
}
