//! The runner of a function of kind sql (`specs/ont/store-sql.md` R33 to
//! R35): one SELECT over the SQL views of a domain's file, under an
//! authorizer that admits reads through those views and a fixed list of
//! functions, and a progress handler that bounds its steps. It writes
//! nothing and removes both hooks on every return.
use ont_core::schema::{FunctionDef, Schema};
use rusqlite::functions::FunctionFlags;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, Statement};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The most rows one call reads; a row past it ends the call (R35).
pub const MAX_SELECT_ROWS: usize = 10_000;
/// The most virtual machine steps one call takes (R35).
pub const MAX_SELECT_STEPS: u64 = 10_000_000;
/// The steps between two calls of the progress handler.
const STEP_INTERVAL: u64 = 1000;
/// The longest message a refusal carries, in bytes.
const MAX_MESSAGE_BYTES: usize = 200;
/// The largest time `ont_day` takes: 9999-12-31T23:59:59Z.
const MAX_DAY_TIME: i64 = 253_402_300_799;

/// The functions a text may call outside a view (R33), lowercase.
pub const SQL_FUNCTIONS: &[&str] = &[
    "json_extract",
    "length",
    "lower",
    "upper",
    "substr",
    "substring",
    "trim",
    "ltrim",
    "rtrim",
    "replace",
    "instr",
    "printf",
    "format",
    "char",
    "unicode",
    "concat",
    "concat_ws",
    "like",
    "glob",
    "abs",
    "round",
    "sign",
    "max",
    "min",
    "count",
    "sum",
    "total",
    "avg",
    "group_concat",
    "coalesce",
    "ifnull",
    "nullif",
    "iif",
    "typeof",
    "ont_minutes",
    "ont_day",
];

/// The answer of one SELECT: its column names and its rows.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectRows {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<SqlCell>>,
}

/// One cell of a row; a BLOB keeps no bytes.
#[derive(Debug, Clone, PartialEq)]
pub enum SqlCell {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob,
}

/// Why a SELECT gave no rows: the first action the authorizer denied, a
/// prepare or step error (the message cut to 200 bytes), or a bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectRefusal {
    Denied {
        action: &'static str,
        name: Option<String>,
    },
    Prepare(String),
    Step(String),
    RowBound,
    StepBound,
}

type Denial = (&'static str, Option<String>);

/// The authorizer's rule (R33).
fn judge(views: &BTreeSet<String>, ctx: &AuthContext<'_>) -> Result<(), Denial> {
    let through_view = ctx.accessor.is_some_and(|a| views.contains(a));
    let read = |table: &str| {
        if views.contains(table) || table == "json_each" || through_view {
            Ok(())
        } else {
            Err(("read", Some(table.to_string())))
        }
    };
    match ctx.action {
        AuthAction::Select => Ok(()),
        AuthAction::Read { table_name, .. } => read(table_name),
        AuthAction::Unknown {
            code: rusqlite::ffi::SQLITE_READ,
            arg1: Some(table_name),
            ..
        } => read(table_name),
        AuthAction::Function { function_name } => {
            let lower = function_name.to_ascii_lowercase();
            if through_view || SQL_FUNCTIONS.contains(&lower.as_str()) {
                Ok(())
            } else {
                Err(("function", Some(function_name.to_string())))
            }
        }
        AuthAction::Insert { table_name } => Err(("insert", Some(table_name.to_string()))),
        AuthAction::Update { table_name, .. } => Err(("update", Some(table_name.to_string()))),
        AuthAction::Delete { table_name } => Err(("delete", Some(table_name.to_string()))),
        AuthAction::Pragma { pragma_name, .. } => Err(("pragma", Some(pragma_name.to_string()))),
        AuthAction::Attach { filename } => Err(("attach", Some(filename.to_string()))),
        AuthAction::Detach { database_name } => Err(("detach", Some(database_name.to_string()))),
        _ => Err(("other", None)),
    }
}

/// Removes the authorizer and the progress handler when dropped, so every
/// return of [`run_select`] leaves the connection as it found it.
struct Hooks<'c>(&'c Connection);
impl Drop for Hooks<'_> {
    fn drop(&mut self) {
        self.0
            .authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
        self.0.progress_handler(0, None::<fn() -> bool>);
    }
}

/// At most [`MAX_MESSAGE_BYTES`] of `text`, cut at a character boundary.
fn cut(text: &str) -> String {
    let mut end = text.len().min(MAX_MESSAGE_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default().to_string()
}

fn message(e: &rusqlite::Error) -> String {
    match e {
        rusqlite::Error::SqliteFailure(_, Some(m)) => cut(m),
        other => cut(&other.to_string()),
    }
}

/// `ont_minutes(a, b)`: both integers, `(b - a) / 60` toward zero; else
/// NULL, and NULL on overflow (R34).
pub(crate) fn minutes(a: ValueRef<'_>, b: ValueRef<'_>) -> Option<i64> {
    match (a, b) {
        (ValueRef::Integer(a), ValueRef::Integer(b)) => b.checked_sub(a).map(|d| d / 60),
        _ => None,
    }
}

/// `ont_day(t)`: an integer time from 0 to 253402300799 as its UTC date
/// `YYYY-MM-DD`; else NULL (R34).
pub(crate) fn day(t: ValueRef<'_>) -> Option<String> {
    let ValueRef::Integer(t) = t else {
        return None;
    };
    if !(0..=MAX_DAY_TIME).contains(&t) {
        return None;
    }
    let (y, m, d) = civil_from_days(t / 86_400);
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

/// The proleptic Gregorian date of a count of days since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// Register the engine's two time functions on the connection.
fn register_functions(connection: &Connection) -> Result<(), SelectRefusal> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    connection
        .create_scalar_function("ont_minutes", 2, flags, |ctx| {
            Ok(minutes(ctx.get_raw(0), ctx.get_raw(1)))
        })
        .map_err(|e| SelectRefusal::Prepare(message(&e)))?;
    connection
        .create_scalar_function("ont_day", 1, flags, |ctx| Ok(day(ctx.get_raw(0))))
        .map_err(|e| SelectRefusal::Prepare(message(&e)))
}

/// The SQL value of a checked parameter (R34).
fn bound_value(value: Option<&Value>) -> Result<SqlValue, SelectRefusal> {
    Ok(match value {
        None | Some(Value::Null) => SqlValue::Null,
        Some(Value::String(s)) => SqlValue::Text(s.clone()),
        Some(Value::Bool(b)) => SqlValue::Integer(i64::from(*b)),
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => match n.as_i64() {
            Some(i) => SqlValue::Integer(i),
            None => return Err(SelectRefusal::Prepare("value_out_of_range".into())),
        },
        Some(Value::Number(n)) => SqlValue::Real(n.as_f64().unwrap_or(f64::NAN)),
        Some(v @ (Value::Array(_) | Value::Object(_))) => SqlValue::Text(v.to_string()),
    })
}

/// Bind each statement parameter `:<name>`: `now` to `now`, a declared
/// parameter to its checked value; any other is `Prepare`.
fn bind(
    stmt: &mut Statement<'_>,
    def: &FunctionDef,
    parameters: &BTreeMap<String, Value>,
    now: u64,
) -> Result<(), SelectRefusal> {
    for i in 1..=stmt.parameter_count() {
        let name = stmt.parameter_name(i).unwrap_or("?").to_string();
        let value = match name.strip_prefix(':') {
            Some("now") => SqlValue::Integer(
                i64::try_from(now)
                    .map_err(|_| SelectRefusal::Prepare("value_out_of_range".into()))?,
            ),
            Some(bare) if def.parameters.contains_key(bare) => bound_value(parameters.get(bare))?,
            _ => {
                return Err(SelectRefusal::Prepare(cut(&format!(
                    "parameter {name} is not declared"
                ))));
            }
        };
        stmt.raw_bind_parameter(i, value)
            .map_err(|e| SelectRefusal::Prepare(message(&e)))?;
    }
    Ok(())
}

fn cell(value: ValueRef<'_>) -> SqlCell {
    match value {
        ValueRef::Null => SqlCell::Null,
        ValueRef::Integer(i) => SqlCell::Integer(i),
        ValueRef::Real(r) => SqlCell::Real(r),
        ValueRef::Text(t) => SqlCell::Text(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(_) => SqlCell::Blob,
    }
}

/// The SQL views of `schema`: `object_<type>` of each type and `link_<link>`
/// of each link.
fn schema_views(schema: &Schema) -> BTreeSet<String> {
    schema
        .object_types
        .keys()
        .map(|t| format!("object_{t}"))
        .chain(schema.link_types.keys().map(|l| format!("link_{l}")))
        .collect()
}

/// The table a read names, when the action is a read.
fn read_table<'c>(ctx: &AuthContext<'c>) -> Option<&'c str> {
    match ctx.action {
        AuthAction::Read { table_name, .. } => Some(table_name),
        AuthAction::Unknown {
            code: rusqlite::ffi::SQLITE_READ,
            arg1: Some(table_name),
            ..
        } => Some(table_name),
        _ => None,
    }
}

/// The object types whose views the text of a function of kind sql reads
/// (`specs/ont/fn.md` R41): the text is prepared on `connection` under the
/// authorizer of [`run_select`] (R33), each allowed read of a view of the
/// schema is kept (a read of the view itself, or of a table through it),
/// the statement is dropped unrun and the hooks are removed on every
/// return. `object_<T>` answers T and `link_<L>` the `from` of L. A denial
/// or a prepare error is refused as [`run_select`] refuses it.
pub fn types_read(
    connection: &Connection,
    schema: &Schema,
    def: &FunctionDef,
) -> Result<BTreeSet<String>, SelectRefusal> {
    let views = schema_views(schema);
    register_functions(connection)?;
    let denial: Arc<Mutex<Option<Denial>>> = Arc::new(Mutex::new(None));
    let read: Arc<Mutex<BTreeSet<String>>> = Arc::new(Mutex::new(BTreeSet::new()));
    let seen = Arc::clone(&denial);
    let kept = Arc::clone(&read);
    let _hooks = Hooks(connection);
    connection.authorizer(Some(move |ctx: AuthContext<'_>| {
        match judge(&views, &ctx) {
            Ok(()) => {
                if let Some(table) = read_table(&ctx)
                    && let Ok(mut kept) = kept.lock()
                {
                    for name in [Some(table), ctx.accessor].into_iter().flatten() {
                        if views.contains(name) {
                            kept.insert(name.to_string());
                        }
                    }
                }
                Authorization::Allow
            }
            Err(found) => {
                if let Ok(mut first) = seen.lock()
                    && first.is_none()
                {
                    *first = Some(found);
                }
                Authorization::Deny
            }
        }
    }));
    let first_denial = || {
        denial
            .lock()
            .ok()
            .and_then(|mut d| d.take())
            .map(|(action, name)| SelectRefusal::Denied { action, name })
    };
    let stmt = match connection.prepare(&def.sql) {
        Ok(stmt) => stmt,
        Err(e) => return Err(first_denial().unwrap_or_else(|| SelectRefusal::Prepare(message(&e)))),
    };
    if let Some(denied) = first_denial() {
        return Err(denied);
    }
    drop(stmt);
    let views_read = read.lock().map(|r| r.clone()).unwrap_or_default();
    let mut types = BTreeSet::new();
    for view in views_read {
        if let Some(t) = view.strip_prefix("object_")
            && schema.object_types.contains_key(t)
        {
            types.insert(t.to_string());
        } else if let Some(l) = view.strip_prefix("link_")
            && let Some(link) = schema.link_types.get(l)
        {
            types.insert(link.from.clone());
        }
    }
    Ok(types)
}

/// Run the SELECT of a function of kind sql on `connection` (a snapshot's
/// or a write transaction's): the authorizer is set before the prepare,
/// the progress handler before the first step, and both are removed on
/// every return. The text's form is trusted (it comes from a checked
/// install, `specs/ont/fn.md` R24).
pub fn run_select(
    connection: &Connection,
    schema: &Schema,
    def: &FunctionDef,
    parameters: &BTreeMap<String, Value>,
    now: u64,
) -> Result<SelectRows, SelectRefusal> {
    let views = schema_views(schema);
    register_functions(connection)?;
    let denial: Arc<Mutex<Option<Denial>>> = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&denial);
    let _hooks = Hooks(connection);
    connection.authorizer(Some(move |ctx: AuthContext<'_>| {
        match judge(&views, &ctx) {
            Ok(()) => Authorization::Allow,
            Err(found) => {
                if let Ok(mut first) = seen.lock()
                    && first.is_none()
                {
                    *first = Some(found);
                }
                Authorization::Deny
            }
        }
    }));
    let first_denial = || {
        denial
            .lock()
            .ok()
            .and_then(|mut d| d.take())
            .map(|(action, name)| SelectRefusal::Denied { action, name })
    };
    let mut stmt = match connection.prepare(&def.sql) {
        Ok(stmt) => stmt,
        Err(e) => return Err(first_denial().unwrap_or_else(|| SelectRefusal::Prepare(message(&e)))),
    };
    if let Some(denied) = first_denial() {
        return Err(denied);
    }
    if !stmt.readonly() {
        return Err(SelectRefusal::Denied {
            action: "other",
            name: None,
        });
    }
    bind(&mut stmt, def, parameters, now)?;
    let columns: Vec<String> = stmt.column_names().iter().map(|c| c.to_string()).collect();
    let steps = Arc::new(AtomicU64::new(0));
    let stopped = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&stopped);
    connection.progress_handler(
        STEP_INTERVAL as i32,
        Some(move || {
            let calls = steps.fetch_add(1, Ordering::Relaxed) + 1;
            if calls.saturating_mul(STEP_INTERVAL) >= MAX_SELECT_STEPS {
                stop.store(true, Ordering::Relaxed);
                return true;
            }
            false
        }),
    );
    let mut rows = Vec::new();
    let mut query = stmt.raw_query();
    loop {
        let row = match query.next() {
            Ok(Some(row)) => row,
            Ok(None) => break,
            Err(e) => {
                return Err(if stopped.load(Ordering::Relaxed) {
                    SelectRefusal::StepBound
                } else {
                    SelectRefusal::Step(message(&e))
                });
            }
        };
        if rows.len() == MAX_SELECT_ROWS {
            return Err(SelectRefusal::RowBound);
        }
        let mut cells = Vec::with_capacity(columns.len());
        for i in 0..columns.len() {
            cells.push(cell(
                row.get_ref(i)
                    .map_err(|e| SelectRefusal::Step(message(&e)))?,
            ));
        }
        rows.push(cells);
    }
    Ok(SelectRows { columns, rows })
}
