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
        match store_err(StoreRefusal::new("store_failure")) {
            Failure::Internal(i) => {
                assert_eq!(i.code, "store_failure");
                assert!(i.file.ends_with("refusal.rs"), "{}", i.file);
            }
            Failure::Refused(r) => panic!("{r:?}"),
        }
    }
}
