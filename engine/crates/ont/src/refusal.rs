//! Refusals (exit 2) and internal errors (exit 1) of the operations.
use crate::store_types::StoreRefusal;
use serde_json::{Map, Value, json};

/// An internal error: `code@file:line` of the place that raised it.
#[derive(Debug)]
pub struct Internal {
    pub code: &'static str,
    pub file: &'static str,
    pub line: u32,
}

/// Raise an [`Internal`] located at the macro's call site.
#[macro_export]
macro_rules! internal {
    ($code:expr) => {
        $crate::Internal {
            code: $code,
            file: file!(),
            line: line!(),
        }
    };
}

/// A refusal of input or admission: a code and extra answer fields.
#[derive(Debug)]
pub struct Refusal {
    pub code: &'static str,
    pub extra: Map<String, Value>,
}
impl Refusal {
    pub fn new(code: &'static str) -> Self {
        Self {
            code,
            extra: Map::new(),
        }
    }
    /// A field form/type refusal. Never attach the rejected value.
    pub fn input(code: &'static str, field: &str, rule: &str) -> Self {
        Self::new(code)
            .with("field", json!(field))
            .with("rule", json!(rule))
    }
    pub fn with(mut self, key: &str, value: Value) -> Self {
        self.extra.insert(key.to_string(), value);
        self
    }
}

/// Ensure every refusal carries a non-empty `hint` member without echoing
/// untrusted input or altering detail-free refusal indistinguishability.
pub(crate) fn ensure_hint(mut refusal: Refusal) -> Refusal {
    let has_hint = refusal
        .extra
        .get("hint")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if !has_hint {
        let hint = default_hint(refusal.code, &refusal.extra);
        refusal.extra.insert("hint".into(), json!(hint));
    }
    refusal
}

pub(crate) fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Fallback hint by refusal code for refusals that did not set a richer
/// context-specific hint at their origin.
fn default_hint(code: &str, extra: &Map<String, Value>) -> &'static str {
    match code {
        "action_ambiguous" => "Specify \"domain\" in the request using one of the listed domains.",
        "action_domain_mismatch" => "Retry the action against the domain that declares it.",
        "action_edits_source_owned" => {
            "Only ontology-owned object types can be modified by actions; update source-owned types with ont index."
        }
        "action_forbidden" => {
            "This action is not granted in the domain schema; check ont action list."
        }
        "action_schema_mismatch" => {
            "Re-read the installed domain schema with ont describe and retry."
        }
        "ambiguous_create_key" => {
            "Upgrade the domain schema so create rules have a single required reference parameter supplying /native_key."
        }
        "ambiguous_rule_target" => {
            "Upgrade the domain schema to set an explicit \"target\": \"$<param>\" on the rule."
        }
        "application_time_out_of_range" => "Use a UTC timestamp at or before year 9999.",
        "backend_marker_invalid" => {
            "Fix <store>/backend.json: only backend, socket_dir, port, database, user and domains, no secret."
        }
        "backup_pin_mismatch" => "Retry ont backup after any concurrent schema install finishes.",
        "backup_target_exists" => "Retry ont backup; the target backup path already exists.",
        "batch_domain_mismatch" => {
            "Group actions by domain; every item in one action batch must belong to the same domain."
        }
        "bind_not_tailnet" => {
            "Bind ont serve to a Tailscale IP in 100.64.0.0/10 or fd7a:115c:a1e0::/48."
        }
        "breaking_change_has_heads" => {
            "PostgreSQL runs no migration: retract the objects behind each pointer in uncovered, or give them values the new schema admits, or keep the definition; then plan again."
        }
        "clock_out_of_range" => "Use a valid --now timestamp within the supported range.",
        "criterion_not_evaluable" => {
            "Ensure referenced objects and properties exist and have comparable types; inspect with ont action validate."
        }
        "derive_forbidden" => {
            "Aggregate requires both read and derive grants on the object type; check ont describe."
        }
        "domain_exists" => {
            "This domain already exists in the store; install a higher schema version instead."
        }
        "door_not_admitted" => {
            "Pass a root-owned pipe or sealed memfd containing one JSON line {\"principal\":\"uid:<nonzero>\"} as root."
        }
        "duplicate_action_id" => "Use a fresh request_id for a distinct action.",
        "duplicate_revision" => "Use a new revision identifier that has not been appended.",
        "filter_too_large" => {
            "Simplify the where filter (max 64 leaves, depth 8, 100 values per in)."
        }
        "function_ambiguous" => {
            "Specify \"domain\" in the request using one of the listed domains."
        }
        "function_answer_invalid" => {
            "Fix the SQL function query so its columns, row count, and types match its declared returns type."
        }
        "function_answer_not_json" => {
            "Fix the function program to emit a single valid JSON value on stdout."
        }
        "function_answer_too_large" => {
            "Narrow the function query or parameters so its JSON answer fits within answer_bytes."
        }
        "function_failed" => {
            "Inspect the function error details and inputs; retry after fixing the underlying failure."
        }
        "function_kind_unsupported" => {
            "Use a SQL function in actions/scenarios or run with the SQL store core."
        }
        "function_program_unusable" => {
            "Install the function executable at an absolute path owned by root/caller without group/other write bits."
        }
        "function_row_bound" => {
            "Add filters or ORDER BY ... LIMIT so the SQL function returns at most 10,000 rows."
        }
        "function_sql_refused" => {
            "Fix the SQL function text to use only allowed views and SQL functions."
        }
        "function_step_bound" => {
            "Narrow the SQL function query so it finishes within the step budget."
        }
        "function_timeout" => {
            "Reduce the function's work or increase timeout_ms in the domain schema."
        }
        "git_unavailable" => "Ensure git is installed and the repository and commit are readable.",
        "group_value_too_large" => {
            "Group by a bounded property whose compact JSON value fits within 1024 bytes."
        }
        "headers_too_large" => "Reduce HTTP request header size.",
        "cross_origin_request" => "Call ont serve from a program, not from a web page.",
        "host_not_allowed" => {
            "Use the listening address as Host, or start ont serve with --allow-host NAME:PORT."
        }
        "content_type_not_json" => "Send POST with Content-Type: application/json.",
        "index_busy" => "Another ont index is running; retry shortly.",
        "index_lock_unavailable" => "Check permissions and lock file path for the store directory.",
        "install_requires_commit" => {
            "Install from Git with ont schema install --from CHECKOUT --commit SHA --path PATH."
        }
        "invalid_action_row" => "Check action_log row fields for the requested outcome.",
        "invalid_argument" => "ont help",
        "invalid_continuation" => {
            "Pass the exact continuation token returned by the previous page for the same query and outcome."
        }
        "invalid_evidence" => {
            "Ensure observation timestamps, lineage, and coverage satisfy the store contract."
        }
        "invalid_filter_operator" => {
            "Use ordering (lt/le/gt/ge) only on string, integer, timestamp, or date properties, and prefix only on strings."
        }
        "invalid_fn_call" => "Check function name, kind, and sha256 digests.",
        "invalid_group_by" => {
            "Use 0 to 2 distinct declared properties from the available list (or {property, bucket: day|month})."
        }
        "invalid_parameter" => {
            "Check parameter names and declared types with ont action list NAME or ont describe."
        }
        "invalid_path" => "Use 1 to 3 forward or reverse link names declared in ont describe.",
        "invalid_request" => "ont help",
        "limit_too_large" => "Reduce limit (1-1000 for search/around/log; 0-100 for get history).",
        "malformed_request" => "Send a valid HTTP/1.1 request with a JSON object body.",
        "method_not_allowed" => "Use GET for /healthz and POST for /mcp and /v1/<op>.",
        "migration_missing" => {
            "Run ont schema plan FILE and add the required migration entries before installing."
        }
        "not_granted" => "Pass a granted role via ONT_ROLE=<role>.",
        "now_at_default_store" => {
            "Omit --now against the default store, or target a scratch store with --store DIR."
        }
        "now_requires_store" => "Pass --store DIR or --sql-store DIR when using --now.",
        "operation_not_served" => {
            "This operation is not exposed by the server; run it locally with ont."
        }
        "peer_not_identified" => "Connect over Tailscale so the peer identity can be resolved.",
        "peer_not_listed" => "Add this peer principal to roles.json in the store directory.",
        "plan_not_accepted" => {
            "Run ont schema plan FILE, record approval, and pass --accepted-by KEY to ont schema install."
        }
        "principal_not_trusted" => "Run ont as uid 0 with matching real and effective uid.",
        "read_only_call" => {
            "Inside a function program (ONT_FN_READ_ONLY=1) only read commands are allowed."
        }
        "render_block_ambiguous" => {
            "Keep only one matching render block per view in the target file."
        }
        "render_block_count" => {
            "Check --expect-blocks against the number of render blocks in the target file."
        }
        "render_block_missing" => {
            "Add the expected render block markers to the target file before rendering."
        }
        "render_busy" => "Another render --write is running on this file; retry shortly.",
        "render_drift" => {
            "Update the file with ont render --write FILE --section VIEW --preimage-dir DIR."
        }
        "render_fence_unclosed" => "Close every render fence marker in the target file.",
        "render_lock_unavailable" => {
            "Check permissions on the target file's directory for creating the render lock."
        }
        "render_preimage_failed" => {
            "Ensure --preimage-dir is a writable directory owned by the caller."
        }
        "render_target_invalid" => "Pass a regular, non-symlink target file path.",
        "render_write_failed" => {
            "Check directory permissions and disk space for writing the rendered file."
        }
        "renewal_goes_back" => {
            "Use an observed_at timestamp at or after the head's current observed_at."
        }
        "request_id_reused" => {
            "Use a new request_id for different action parameters, or resend the exact original request to replay."
        }
        "request_too_large" => "Keep the JSON request body within 65,536 bytes.",
        "response_too_large" => "Narrow the query with a smaller limit, select, or filters.",
        "result_too_large" => {
            "Narrow the query with a where filter or smaller scope so at most 10,000 heads are scanned."
        }
        "revision_conflict" => {
            "Re-read current object revisions via ont get or ont action validate and retry with updated expected revisions."
        }
        "role_not_admitted" => match extra.get("detail").and_then(Value::as_str) {
            Some("roles_file_absent") => {
                "Create roles.json in the store directory mapping principals to allowed roles."
            }
            Some("roles_file_unusable") => {
                "Fix roles.json in the store directory (regular file, owned by root/caller, no group/other write bits, valid JSON)."
            }
            Some("not_server_role") => {
                "Omit per-call role or match the MCP server's ONT_ROLE / X-Ont-Role."
            }
            _ => "Use a role admitted for your principal in roles.json via ONT_ROLE=<role>.",
        },
        "rule_reference_unavailable" => {
            "Verify the referenced object exists, is live, and is within your read grants."
        }
        "rule_value_stale" => {
            "Refresh the stale source-owned object with ont index before retrying."
        }
        "rule_value_unavailable" => {
            "Ensure the referenced object holds a non-null value for the required property."
        }
        "schema_file_unreadable" => {
            "Check that the schema file exists, is readable, and is a regular file."
        }
        "schema_frozen" => {
            "Schema installs for this domain are frozen by schema-freeze.json during the soak window; wait until the operator removes schema-freeze.json."
        }
        "schema_gen_refused" => {
            "Fix the schema file so ont schema check passes before generating code."
        }
        "schema_path_not_found" => "Verify --path exists at the given --commit in --from.",
        "schema_pin_mismatch" => {
            "Check store integrity; the installed schema bytes do not match the recorded pin."
        }
        "schema_version_conflict" => {
            "Bump the schema version above the currently installed version."
        }
        "schema_violation" => {
            "Fix the reported schema violations and re-verify with ont schema check FILE."
        }
        "scope_conflict" => "Match the existing object's scope or use a different native_key.",
        "server_busy" => "Server is at capacity; retry shortly.",
        "snapshot_too_large" => {
            "Reduce the number of objects or linked records touched by the action."
        }
        "store_busy" => "Another writer holds the SQLite lock; retry shortly.",
        "store_commit_unknown" => {
            "The commit may be recorded. Check the store before repeating; repeat only with the same request_id if one was given."
        }
        "store_frozen" => {
            "Store writes are frozen by freeze.json during cutover; reads remain available until the operator removes freeze.json."
        }
        "store_not_found" => {
            "Check --store / --sql-store path; pass an existing ont-sql store directory."
        }
        "store_path_is_symlink" => {
            "Pass a real, non-symlink path for the store directory and its files."
        }
        "submission_criteria" => {
            "Inspect failed criteria with ont action validate and satisfy them before applying."
        }
        "unavailable" => {
            "Check the object id, type, or view name and your read grants with ont describe."
        }
        "undeclared_property" => "Check declared property names for this type with ont describe.",
        "unknown_action" => "List available action types with ont action list.",
        "unknown_domain" => "List installed readable domains with ont describe.",
        "unknown_edit" => "Ensure every edit references a distinct, unlogged history sequence.",
        "unknown_endpoint" => {
            "Use /healthz, /mcp, or /v1/<op> (describe, get, search, around, aggregate, log, render, fn, action/list, action/validate, action/apply)."
        }
        "unknown_function" => "List available functions with ont describe.",
        "unknown_schema_version" => "Use a schema version installed in this domain.",
        "unknown_source" => "List configured sources with ont describe.",
        "unknown_type" => "List declared object types with ont describe.",
        "unknown_view" => "List available views with ont describe.",
        "unsupported_group_property" => {
            "Group by a bounded scalar, enum, ref, or day/month bucket of a timestamp/date property."
        }
        "unsupported_metric" => {
            "Use count, sum/avg on integer properties, or min/max on integer, timestamp, date, or decimal properties."
        }
        "unsupported_transfer_encoding" => {
            "Send a fixed Content-Length body instead of chunked transfer encoding."
        }
        "value_out_of_range" => "Keep integer values within signed 64-bit bounds.",
        "wrong_value_type" => {
            "Check the property's declared type with ont describe and supply a matching JSON value."
        }
        _ => "Run ont help for command usage and ont describe for schema details.",
    }
}

/// How an operation fails.
#[derive(Debug)]
pub enum Failure {
    Refused(Refusal),
    Internal(Internal),
}
impl From<Refusal> for Failure {
    fn from(r: Refusal) -> Self {
        Self::Refused(r)
    }
}
impl From<Internal> for Failure {
    fn from(i: Internal) -> Self {
        Self::Internal(i)
    }
}

/// A store refusal becomes a refusal, except `store_failure` (a damaged or
/// foreign store), which is internal and located at the caller.
#[track_caller]
pub fn store_err(e: StoreRefusal) -> Failure {
    if e.code == "store_failure" {
        let at = std::panic::Location::caller();
        return Failure::Internal(Internal {
            code: "store_failure",
            file: at.file(),
            line: at.line(),
        });
    }
    if e.code == "store_upgrade_required" {
        return Refusal::new("store_upgrade_required")
            .with("field", json!("--store"))
            .with("hint", json!("This store needs a one-time upgrade by a write of its owner: `ont index` on the work store (its Lead), or the start of the service that owns a private store."))
            .into();
    }
    if e.code == "projection_stale" {
        return Refusal::new("projection_stale").with("hint", json!(
            "Repair with ont --store STORE schema install FILE (the identical installed schema); use --from CHECKOUT --commit SHA --path PATH for a pinned install."
        )).into();
    }
    if e.code == "store_path_is_symlink" {
        return Refusal::input(
            "store_path_is_symlink",
            "--store",
            "the store path, parent directories and adjacent files must not be symbolic links",
        )
        .into();
    }
    let mut refusal = Refusal::new(e.code);
    if let Some(v) = &e.violation {
        refusal = refusal.with("violation", json!(v));
    }
    Failure::Refused(refusal)
}

/// `match` a store result, returning the located failure from the caller.
macro_rules! st {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(e) => return Err($crate::refusal::store_err(e)),
        }
    };
}
/// `match` an `std::io` result, returning an internal error with `code`.
macro_rules! io {
    ($e:expr, $code:expr) => {
        match $e {
            Ok(v) => v,
            Err(_) => return Err($crate::Failure::Internal($crate::internal!($code))),
        }
    };
}
pub(crate) use io;
pub(crate) use st;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn store_busy_is_a_refusal_and_store_failure_is_internal() {
        match store_err(StoreRefusal::busy()) {
            Failure::Refused(r) => assert_eq!(r.code, "store_busy"),
            Failure::Internal(i) => panic!("{i:?}"),
        }
        match store_err(StoreRefusal::new("store_commit_unknown")) {
            Failure::Refused(r) => {
                let r = ensure_hint(r);
                assert_eq!(r.code, "store_commit_unknown");
                assert_eq!(
                    r.extra.get("hint").and_then(Value::as_str),
                    Some(
                        "The commit may be recorded. Check the store before repeating; repeat only with the same request_id if one was given."
                    )
                );
            }
            Failure::Internal(i) => panic!("{i:?}"),
        }
        match store_err(StoreRefusal::new("store_failure")) {
            Failure::Internal(i) => {
                assert_eq!(i.code, "store_failure");
                assert!(i.file.ends_with("refusal.rs"), "{}", i.file);
            }
            Failure::Refused(r) => panic!("{r:?}"),
        }
    }
}
