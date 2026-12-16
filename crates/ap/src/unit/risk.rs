//! Risk-tier classification for units (`Tier1Low` / `Tier2Medium` / `Tier3High`), used by `ap work`
//! to gate automatic Page Writer dispatch to high-risk draft units only.
use crate::review::{Reading, write_set_pattern};
use serde_json::Value;

/// High-risk `kind` values (each a value of `unit_kind` of `ontology/work.schema.json`) that always
/// classify as `RiskTier::High`.
const HIGH_KINDS: [&str; 1] = ["schema"];
/// Maximum `estimate_lines` for a docs/tests change to classify as `RiskTier::Low`.
const LOW_LINES_MAX: u64 = 300;

/// Risk tier of a unit for the lean pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RiskTier {
    Low,
    Medium,
    High,
}

impl RiskTier {
    /// Canonical lowercase label (`"low"`, `"medium"`, `"high"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// Whether `x` lies strictly under directory `d`: starts with `d/` and has at least one byte more.
fn strictly_under(x: &str, d: &str) -> bool {
    x.strip_prefix(d)
        .is_some_and(|tail| tail.starts_with('/') && tail.len() > 1)
}

/// Whether a write-set pattern `p` meets or matches a guarded pattern `g` from
/// `units.approval.guarded`.
fn matches_guarded(p: &str, g: &str) -> bool {
    let mp = write_set_pattern(p);
    let mg = write_set_pattern(g);
    let by_write_pattern = match (mp.reading, mg.reading) {
        (Reading::Exact(x), Reading::Exact(y)) => x == y,
        (Reading::Exact(x), Reading::Below(d)) | (Reading::Below(d), Reading::Exact(x)) => {
            strictly_under(x, d)
        }
        (Reading::Below(d), Reading::Below(e)) => {
            d == e || strictly_under(d, e) || strictly_under(e, d)
        }
    };
    if by_write_pattern {
        return true;
    }
    // Support general glob patterns (such as `*.sql` or `deploy/*.service`) in `guarded_patterns`.
    g.contains('*') && !g.ends_with("/**") && crate::run::glob(g, p)
}

/// Whether a write-set entry is strictly docs, README, or tests.
fn is_low_risk_path(pattern: &str) -> bool {
    let base = pattern.strip_suffix("/**").unwrap_or(pattern);
    if base.is_empty() {
        return false;
    }
    if base == "docs"
        || base.starts_with("docs/")
        || base == "README.md"
        || base.ends_with("/README.md")
    {
        return true;
    }
    // Test directories and conventional test file names.
    if base == "tests"
        || base.starts_with("tests/")
        || base.contains("/tests/")
        || base.ends_with("/tests")
    {
        return true;
    }
    let file = base.rsplit('/').next().unwrap_or(base);
    file.starts_with("test_")
        || file.contains("_test.")
        || file.contains(".test.")
        || file.contains(".spec.")
}

/// The distinct reasons a unit is High, in contract order.
pub fn high_reasons(unit: &Value, guarded: &[String]) -> Vec<&'static str> {
    let mut reasons = Vec::new();
    let patterns: Vec<&str> = unit["write_set"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if HIGH_KINDS.contains(&unit["kind"].as_str().unwrap_or_default()) {
        reasons.push("kind");
    }
    if unit["class"] == "effect" {
        reasons.push("class_effect");
    }
    if patterns
        .iter()
        .any(|p| guarded.iter().any(|g| matches_guarded(p, g)))
    {
        reasons.push("guarded");
    }
    if patterns.iter().any(|p| super::object::only_protected(p)) {
        reasons.push("protected");
    }
    reasons
}

/// Classify a unit into its risk tier.
pub fn classify(unit: &Value, guarded_patterns: &[String]) -> RiskTier {
    let write_set: Vec<&str> = unit["write_set"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !high_reasons(unit, guarded_patterns).is_empty()
        || (unit["class"] == "contract" && write_set.is_empty())
    {
        return RiskTier::High;
    }

    let small_estimate = unit["estimate_lines"]
        .as_u64()
        .is_some_and(|n| n <= LOW_LINES_MAX);
    if small_estimate && !write_set.is_empty() && write_set.iter().all(|p| is_low_risk_path(p)) {
        return RiskTier::Low;
    }

    RiskTier::Medium
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn high_risk_for_critical_kinds_effect_class_guarded_paths_and_empty_contract_write_set() {
        let guarded = vec![
            "ontology/**".to_owned(),
            "deploy/**".to_owned(),
            "host/etc/agent-platform/policy.json".to_owned(),
            "*.sql".to_owned(),
        ];

        // High kinds: schema.
        for kind in HIGH_KINDS {
            let u = json!({"class": "contract", "kind": kind, "write_set": ["crates/ap/src/a.rs"], "estimate_lines": 50});
            assert_eq!(classify(&u, &[]), RiskTier::High, "kind={kind}");
            assert_eq!(classify(&u, &[]).as_str(), "high");
        }

        // Even a plain unit with a high kind is High.
        let plain_schema = json!({"class": "plain", "kind": "schema", "write_set": ["docs/a.md"], "estimate_lines": 10});
        assert_eq!(classify(&plain_schema, &[]), RiskTier::High);

        // Kinds the schema has but that are not high stay below High.
        let plain_removal = json!({"class": "contract", "kind": "removal", "write_set": ["docs/a.md"], "estimate_lines": 10});
        assert_eq!(classify(&plain_removal, &[]), RiskTier::Low);

        // Effect class is always High.
        let effect = json!({"class": "effect", "write_set": ["docs/a.md"], "estimate_lines": 20});
        assert_eq!(classify(&effect, &[]), RiskTier::High);

        // Empty or missing write_set on a contract unit is High.
        let empty_contract = json!({"class": "contract", "write_set": []});
        assert_eq!(classify(&empty_contract, &[]), RiskTier::High);
        let missing_ws_contract = json!({"class": "contract"});
        assert_eq!(classify(&missing_ws_contract, &[]), RiskTier::High);

        // Guarded directory match (<dir>/** vs exact file or subdir/**).
        let guarded_file = json!({"class": "contract", "write_set": ["ontology/work.schema.json"], "estimate_lines": 20});
        assert_eq!(classify(&guarded_file, &guarded), RiskTier::High);
        let guarded_subtree =
            json!({"class": "contract", "write_set": ["deploy/sub/**"], "estimate_lines": 20});
        assert_eq!(classify(&guarded_subtree, &guarded), RiskTier::High);

        // Exact guarded file match.
        let exact_guarded = json!({"class": "contract", "write_set": ["host/etc/agent-platform/policy.json"], "estimate_lines": 5});
        assert_eq!(classify(&exact_guarded, &guarded), RiskTier::High);

        // General glob match in guarded_patterns.
        let glob_guarded =
            json!({"class": "contract", "write_set": ["migrations/001.sql"], "estimate_lines": 15});
        assert_eq!(classify(&glob_guarded, &guarded), RiskTier::High);

        // Broad write_set covering a guarded subtree is also High.
        let broad_ws = json!({"class": "contract", "write_set": ["host/**"], "estimate_lines": 10});
        assert_eq!(classify(&broad_ws, &guarded), RiskTier::High);
    }

    /// Every member of `HIGH_KINDS` is a value of the schema's `unit_kind`.
    #[test]
    fn high_kinds_are_values_of_unit_kind() {
        let file = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../ontology/work.schema.json"
        );
        let bytes = std::fs::read(file).unwrap_or_default();
        let schema: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        let values: Vec<&str> = schema["value_types"]["unit_kind"]["enum"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        assert!(!values.is_empty(), "the enum of unit_kind is read");
        for kind in HIGH_KINDS {
            assert!(values.contains(&kind), "{kind} is no value of unit_kind");
        }
    }

    /// The tracked policy guards the control paths that decide readiness, review, approval, merge,
    /// policy, delivery, and execution.
    #[test]
    fn tracked_policy_guards_the_control_paths() {
        let file = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../host/etc/agent-platform/policy.json"
        );
        let bytes = std::fs::read(file).unwrap_or_default();
        let policy: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        let guarded: Vec<String> = policy["units"]["approval"]["guarded"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        assert_eq!(guarded.len(), 61, "the guarded list is read");
        // The whole ap source tree is guarded by one pattern, with no narrower entry under it.
        assert!(
            guarded.iter().any(|g| g == "crates/ap/src/**"),
            "crates/ap/src/** is listed"
        );
        assert!(
            guarded
                .iter()
                .all(|g| g == "crates/ap/src/**" || !g.starts_with("crates/ap/src/")),
            "no other entry begins with crates/ap/src/"
        );
        // The build inputs and toolchain outside crates/ap/src/ are listed by name; paths under
        // crates/ap/src/ are guarded through crates/ap/src/** (classified below).
        for pattern in [
            "crates/ap/Cargo.toml",
            "crates/ap/build.rs",
            "rust-toolchain.toml",
        ] {
            assert!(guarded.iter().any(|g| g == pattern), "{pattern} is listed");
        }
        for path in [
            "specs/ap/unit-run.md",
            "specs/ap/policy.md",
            "crates/ap/src/unit/drive.rs",
            "crates/ap/src/unit/risk.rs",
            "crates/ap/src/review.rs",
            "crates/ap/src/policy.rs",
            "crates/ap/src/work.rs",
            "crates/ap/src/unit/frames/implementer.md",
            "crates/ap/Cargo.toml",
            "crates/ap/build.rs",
            "rust-toolchain.toml",
        ] {
            let u = json!({"class": "contract", "kind": "rust", "write_set": [path], "estimate_lines": 10});
            assert_eq!(classify(&u, &guarded), RiskTier::High, "{path}");
            assert!(
                high_reasons(&u, &guarded).contains(&"guarded"),
                "{path} should be guarded"
            );
        }
        // Every file under crates/ap/src/ is guarded, listed or not.
        let u = json!({"class": "contract", "kind": "rust", "write_set": ["crates/ap/src/status/quota.rs"], "estimate_lines": 10});
        assert_eq!(classify(&u, &guarded), RiskTier::High);
        // A path outside the guarded set is not.
        let unguarded = json!({"class": "contract", "kind": "rust", "write_set": ["crates/other/src/lib.rs"], "estimate_lines": 10});
        assert_eq!(classify(&unguarded, &guarded), RiskTier::Medium);
        let u = json!({"class": "contract", "kind": "rust", "write_set": ["specs/ap/measure.md"], "estimate_lines": 10});
        assert_eq!(classify(&u, &guarded), RiskTier::High);
    }

    #[test]
    fn low_risk_for_plain_and_small_docs_specs_content_readme_or_tests() {
        let guarded = vec!["ontology/**".to_owned()];

        // Plain class alone does not make a code change Low.
        let plain = json!({"class": "plain", "write_set": ["crates/ap/src/work.rs"], "estimate_lines": 600});
        assert_eq!(classify(&plain, &guarded), RiskTier::Medium);
        assert_eq!(classify(&plain, &guarded).as_str(), "medium");

        // A small unit touching docs, README and tests is Low.
        let docs_only = json!({
            "class": "contract",
            "estimate_lines": 300,
            "write_set": [
                "docs/guide.md",
                "README.md",
                "crates/ap/README.md",
                "crates/ap/tests/measure.rs"
            ]
        });
        assert_eq!(classify(&docs_only, &guarded), RiskTier::Low);
        assert_eq!(
            classify(
                &json!({"write_set": ["ci/test_readout.py"], "estimate_lines": 1}),
                &[]
            ),
            RiskTier::High
        );

        // Subtree globs under docs/tests with <= 300 lines -> Low.
        let subtree_low = json!({
            "class": "contract",
            "estimate_lines": 120,
            "write_set": ["docs/**", "tests/**"]
        });
        assert_eq!(classify(&subtree_low, &guarded), RiskTier::Low);

        // Over 300 lines even for docs -> Medium (not Low).
        let big_docs = json!({
            "class": "contract",
            "estimate_lines": 301,
            "write_set": ["docs/guide.md"]
        });
        assert_eq!(classify(&big_docs, &guarded), RiskTier::Medium);

        // Missing estimate_lines on contract docs -> Medium (not Low).
        let no_est_docs = json!({
            "class": "contract",
            "write_set": ["docs/guide.md"]
        });
        assert_eq!(classify(&no_est_docs, &guarded), RiskTier::Medium);

        // Docs path that matches a guarded pattern -> High (guarded wins over Low!).
        let guarded_specs = vec!["docs/**".to_owned()];
        assert_eq!(classify(&docs_only, &guarded_specs), RiskTier::High);
    }

    // spec: specs/ap/unit.md#R65
    #[test]
    fn high_for_a_pattern_that_can_only_match_protected_paths() {
        let unit = json!({"class":"contract", "write_set":["specs/**"]});
        assert_eq!(high_reasons(&unit, &[]), vec!["protected"]);
        assert_eq!(classify(&unit, &[]), RiskTier::High);
        let all = json!({"kind":"schema", "class":"effect", "write_set":["specs/**"]});
        assert_eq!(
            high_reasons(&all, &["specs/**".into()]),
            vec!["kind", "class_effect", "guarded", "protected"]
        );
    }

    // spec: specs/ap/unit.md#R65
    #[test]
    fn plain_alone_is_not_low() {
        assert_eq!(
            classify(
                &json!({"class":"plain", "write_set":["src/a.rs"], "estimate_lines":1}),
                &[]
            ),
            RiskTier::Medium
        );
        assert_eq!(
            classify(
                &json!({"class":"plain", "write_set":["docs/a.md"], "estimate_lines":1}),
                &[]
            ),
            RiskTier::Low
        );
    }

    #[test]
    fn medium_risk_for_standard_non_guarded_code_changes() {
        let guarded = vec!["ontology/**".to_owned(), "deploy/**".to_owned()];

        let rust_code = json!({
            "class": "contract",
            "kind": "rust",
            "estimate_lines": 250,
            "write_set": ["crates/ap/src/work.rs", "crates/ap/tests/work.rs"]
        });
        assert_eq!(classify(&rust_code, &guarded), RiskTier::Medium);
        assert_eq!(classify(&rust_code, &guarded).as_str(), "medium");

        let large_code = json!({
            "class": "contract",
            "kind": "rust",
            "estimate_lines": 700,
            "write_set": ["crates/ap/src/**"]
        });
        assert_eq!(classify(&large_code, &guarded), RiskTier::Medium);
    }
}
