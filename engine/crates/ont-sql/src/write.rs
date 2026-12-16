//! The write transaction: appends, the action log and function calls.
use crate::read::{
    ActionLogQuery, AppliedAction, DomainRead, Head, HeadAccess, HeadWithRow, HistoryRow,
    InstallProvenance, LoggedAction, ObjectViewRow, RefusedAction, RefusedActionsQuery, Snapshot,
    count_applied, decode_word, read_action_log_page, read_head, read_head_access, read_head_row,
    read_heads_by_keys, read_history, read_history_page, read_last_applied_seq,
    read_latest_install_provenance, read_live_keys, read_logged, read_object_view_page,
    read_refused_actions_page, read_scan_heads, word,
};
use crate::select::{
    SelectRefusal, SelectRows, run_select as select_run, types_read as select_types,
};
use crate::{Refusal, db, esc, open_reader_mode, to_i64};
use ont_core::schema::{FunctionDef, PropertyType, Schema, SchemaPin, SchemaSet, codes};
use ont_core::{Change, Id, Knowledge, Observation, Scope};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// One edit of an object of the domain: the `Id` is the domain schema's
/// namespace with `object_type` and `key`.
#[derive(Debug, Clone, PartialEq)]
pub struct Edit {
    pub object_type: String,
    pub key: String,
    pub scope: Scope,
    pub observation: Observation,
    pub ingested_at: u64,
}

/// One row of `action_log`, applied or refused.
#[derive(Debug, Clone, PartialEq)]
pub struct ActionRow {
    pub action_id: Option<String>,
    pub action_type: String,
    pub actor: Value,
    pub submitted_at: u64,
    pub parameters: Value,
    pub basis: Value,
    /// History sequences of the action's edits, in order.
    pub edits: Vec<i64>,
    pub outcome: String,
    pub code: Option<String>,
    pub failed: Option<Value>,
    pub request_id: Option<String>,
    pub elapsed_ms: Option<u64>,
    pub functions: Vec<Value>,
}

/// One call of a declared function (`specs/ont/store-sql.md` R16): `Ok` is
/// its answer, `Err` its refusal code; the digests are lowercase sha256 hex
/// of the function's text and of the request's canonical parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct FnCall {
    pub function: String,
    pub kind: String,
    pub text_sha256: String,
    pub actor: Value,
    pub called_at: u64,
    pub parameters_sha256: String,
    pub answer: Result<Value, String>,
    pub elapsed_ms: u64,
    pub action_seq: Option<u64>,
}

/// The most bytes of an answer `fn_calls` keeps whole; above it only the
/// digest (R16).
pub const MAX_LOGGED_ANSWER_BYTES: usize = 8192;

/// 64 lowercase hexadecimal digits.
fn valid_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The lowercase sha256 of `bytes`.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The handle of one IMMEDIATE transaction on one domain's file.
pub struct Write<'a> {
    tx: Transaction<'a>,
    domain: &'a str,
    set: &'a SchemaSet,
    schema: &'a Schema,
    pin: &'a SchemaPin,
    /// The store's directory, where the other domains' files are (R31).
    dir: &'a Path,
    /// Whether a step of R40 is open.
    step: bool,
}

fn json_text(value: &impl serde::Serialize) -> Result<String, Refusal> {
    serde_json::to_string(value).map_err(|_| Refusal::store_failure())
}

fn check_ref_namespaces(
    set: &SchemaSet,
    ty: &PropertyType,
    value: &Value,
    pointer: &str,
) -> Result<(), Refusal> {
    match ty {
        PropertyType::Ref(r) => {
            let id: Id = serde_json::from_value(value.clone())
                .map_err(|_| Refusal::violation(codes::WRONG_VALUE_TYPE, pointer))?;
            let Some(target) = set
                .schema_of(&r.target)
                .or_else(|| set.schema_of_interface(&r.target))
            else {
                return Ok(());
            };
            if id.namespace != target.namespace {
                return Err(Refusal::violation(codes::REF_NAMESPACE_MISMATCH, pointer));
            }
            Ok(())
        }
        PropertyType::Array(a) => {
            if let Value::Array(items) = value {
                for item in items {
                    check_ref_namespaces(set, &a.array, item, pointer)?;
                }
            }
            Ok(())
        }
        PropertyType::Struct(s) => {
            if let Value::Object(map) = value {
                for (name, ty) in &s.struct_ {
                    if let Some(v) = map.get(name) {
                        check_ref_namespaces(set, ty, v, pointer)?;
                    }
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// The change of `next` against `previous`: a new or different property is a
/// member with its knowledge, one removed is the member `null`.
fn changes(
    previous: &BTreeMap<String, Knowledge>,
    next: &BTreeMap<String, Knowledge>,
) -> BTreeMap<String, Option<Knowledge>> {
    let mut out: BTreeMap<String, Option<Knowledge>> = next
        .iter()
        .filter(|(name, k)| previous.get(*name) != Some(*k))
        .map(|(name, k)| (name.clone(), Some(k.clone())))
        .collect();
    for name in previous.keys() {
        if !next.contains_key(name) {
            out.insert(name.clone(), None);
        }
    }
    out
}

impl<'a> Write<'a> {
    pub(crate) fn new(
        tx: Transaction<'a>,
        domain: &'a str,
        set: &'a SchemaSet,
        dir: &'a Path,
    ) -> Result<Self, Refusal> {
        let schema = set.schema(domain).ok_or_else(Refusal::store_failure)?;
        let pin = set.pin(domain).ok_or_else(Refusal::store_failure)?;
        Ok(Self {
            tx,
            domain,
            set,
            schema,
            pin,
            dir,
            step: false,
        })
    }
    pub(crate) fn commit(self) -> Result<(), Refusal> {
        db(self.tx.commit())
    }
    pub(crate) fn rollback(self) -> Result<(), Refusal> {
        db(self.tx.rollback())
    }

    /// Open a step of the transaction (`specs/ont/store-sql.md` R40):
    /// `SAVEPOINT ont_step`; inside an open step `store_failure`.
    pub fn begin_step(&mut self) -> Result<(), Refusal> {
        if self.step {
            return Err(Refusal::store_failure());
        }
        db(self.tx.execute_batch("SAVEPOINT ont_step"))?;
        self.step = true;
        Ok(())
    }

    /// Close the open step (R40): kept, `RELEASE ont_step`; else
    /// `ROLLBACK TO ont_step` then `RELEASE ont_step`, the transaction's
    /// rows then those it held at [`Write::begin_step`]. Without an open
    /// step `store_failure`.
    pub fn end_step(&mut self, keep: bool) -> Result<(), Refusal> {
        if !self.step {
            return Err(Refusal::store_failure());
        }
        self.step = false;
        if !keep {
            db(self.tx.execute_batch("ROLLBACK TO ont_step"))?;
        }
        db(self.tx.execute_batch("RELEASE ont_step"))
    }

    /// The schema set this transaction checks against.
    pub fn schema_set(&self) -> &SchemaSet {
        self.set
    }

    /// An object's head as this transaction sees it.
    pub fn head(&self, object_type: &str, key: &str) -> Result<Option<Head>, Refusal> {
        read_head(&self.tx, self.domain, object_type, key)
    }

    /// Append one edit: check it, write its history row and its head; the
    /// answer is the row's sequence.
    pub fn append(&mut self, edit: &Edit) -> Result<i64, Refusal> {
        let Edit {
            object_type,
            key,
            scope,
            observation,
            ingested_at: _,
        } = edit;
        let schema = self.schema;
        // (a)
        ont_core::observation_payload(observation).map_err(|e| Refusal::new(e.code()))?;
        // (b)
        let id = Id {
            object_type: object_type.clone(),
            namespace: schema.namespace.clone(),
            native_key: key.clone(),
        };
        id.validate().map_err(|_| Refusal::new("invalid_request"))?;
        // (b2)
        if observation.change == Change::Initial && observation.supersedes.is_some() {
            return Err(Refusal::violation(
                codes::INVALID_CHANGE_KIND,
                "/supersedes",
            ));
        }
        // (c)
        observation
            .validate()
            .map_err(|_| Refusal::new("invalid_evidence"))?;
        // (d)
        if !schema.object_types.contains_key(object_type) {
            return Err(Refusal::violation(
                codes::UNKNOWN_TYPE,
                format!("/object_types/{}", esc(object_type)),
            ));
        }
        // (e)
        let Scope::Domain {
            namespace,
            domain,
            keys,
        } = scope
        else {
            return Err(Refusal::violation(codes::SCOPE_DOMAIN_MISMATCH, "/scope"));
        };
        if *domain != schema.domain {
            return Err(Refusal::violation(
                codes::SCOPE_DOMAIN_MISMATCH,
                "/scope/domain",
            ));
        }
        if *namespace != schema.namespace {
            return Err(Refusal::violation(
                codes::SCOPE_NAMESPACE_MISMATCH,
                "/scope/namespace",
            ));
        }
        let declared: BTreeSet<&str> = schema.scope_keys.iter().map(String::as_str).collect();
        let given: BTreeSet<&str> = keys.keys().map(String::as_str).collect();
        if keys.iter().any(|(k, v)| k.is_empty() || v.is_empty()) || given != declared {
            return Err(Refusal::violation(
                codes::SCOPE_KEYS_MISMATCH,
                "/scope/keys",
            ));
        }
        // (f)
        if observation.change == Change::Backfill {
            return Err(Refusal::violation(codes::INVALID_CHANGE_KIND, "/change"));
        }
        // (g)
        if observation.change != Change::Retraction {
            self.set
                .validate_fields(object_type, &observation.fields)
                .map_err(|v| Refusal::schema(vec![v]))?;
            if let Some(props) = schema.object_types.get(object_type).map(|t| &t.properties) {
                for (name, prop) in props {
                    if let Some(Knowledge::Value(v)) = observation.fields.get(name) {
                        check_ref_namespaces(
                            self.set,
                            &prop.ty,
                            v,
                            &format!("/fields/{}", esc(name)),
                        )?;
                    }
                }
            }
        }
        write_edit(&self.tx, self.domain, edit, self.pin.version)
    }

    /// Renew the head of an object in place (`specs/ont/store-sql.md` R38):
    /// the `observed_at` and `fresh_until` of the history row of its
    /// `heads.sequence` change, every other column and row stays. It refuses
    /// as `ont-store`'s renewal and then writes nothing.
    pub fn renew(
        &mut self,
        object_type: &str,
        key: &str,
        observed_at: u64,
        fresh_until: u64,
    ) -> Result<(), Refusal> {
        let head = read_head(&self.tx, self.domain, object_type, key)?
            .filter(|h| !h.retracted)
            .ok_or_else(|| Refusal::new("revision_conflict"))?;
        let row = read_head_row(&self.tx, self.domain, &head)?;
        if observed_at < row.observed_at {
            return Err(Refusal::new("renewal_goes_back"));
        }
        let observation = Observation {
            revision: row.revision,
            source_revision: row.source_revision,
            observed_at,
            fresh_until,
            change: row.change,
            supersedes: row.supersedes,
            coverage: row.coverage,
            fields: head.fields,
            lineage: row.lineage,
        };
        observation
            .validate()
            .map_err(|_| Refusal::new("invalid_evidence"))?;
        ont_core::observation_payload(&observation).map_err(|e| Refusal::new(e.code()))?;
        let changed = db(self.tx.execute(
            "UPDATE history SET observed_at=?1, fresh_until=?2 WHERE sequence=?3",
            params![to_i64(observed_at)?, to_i64(fresh_until)?, head.sequence],
        ))?;
        if changed != 1 {
            return Err(Refusal::store_failure());
        }
        Ok(())
    }

    /// Log one action, applied or refused; the answer is its `seq`.
    pub fn log_action(&mut self, row: &ActionRow) -> Result<i64, Refusal> {
        let shape = match row.outcome.as_str() {
            "applied" => row.action_id.is_some() && row.code.is_none() && row.failed.is_none(),
            "refused" => row.action_id.is_none() && row.code.is_some() && row.edits.is_empty(),
            _ => false,
        };
        if !shape {
            return Err(Refusal::new("invalid_action_row"));
        }
        let mut seen = BTreeSet::new();
        let mut edits = Vec::new();
        for sequence in &row.edits {
            if !seen.insert(*sequence) {
                return Err(Refusal::new("unknown_edit"));
            }
            let found: Option<(String, String, String, String)> = db(self
                .tx
                .query_row(
                    "SELECT type,key,revision,change FROM history WHERE sequence=?1",
                    params![sequence],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional())?;
            let Some((object_type, native_key, revision, change)) = found else {
                return Err(Refusal::new("unknown_edit"));
            };
            let logged: bool = db(self.tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM action_edits WHERE history_sequence=?1)",
                params![sequence],
                |r| r.get(0),
            ))?;
            if logged {
                return Err(Refusal::new("unknown_edit"));
            }
            let change: Change = decode_word(change)?;
            let id = Id {
                object_type,
                namespace: self.schema.namespace.clone(),
                native_key,
            };
            edits.push(json!({"id": id, "revision": revision, "change": change}));
        }
        if let Some(action_id) = &row.action_id {
            let duplicate: bool = db(self.tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM action_log WHERE action_id=?1)",
                params![action_id],
                |r| r.get(0),
            ))?;
            if duplicate {
                return Err(Refusal::new("duplicate_action_id"));
            }
        }
        let failed = row.failed.as_ref().map(json_text).transpose()?;
        let elapsed = row.elapsed_ms.map(to_i64).transpose()?;
        db(self.tx.execute(
            "INSERT INTO action_log(action_id,action_type,domain,schema_domain,schema_version,actor,submitted_at,parameters,basis,edits,outcome,code,failed,request_id,elapsed_ms,functions) VALUES (?1,?2,?3,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
            params![
                row.action_id,
                row.action_type,
                self.domain,
                to_i64(self.pin.version)?,
                json_text(&row.actor)?,
                to_i64(row.submitted_at)?,
                json_text(&row.parameters)?,
                json_text(&row.basis)?,
                json_text(&edits)?,
                row.outcome,
                row.code,
                failed,
                row.request_id,
                elapsed,
                json_text(&row.functions)?,
            ],
        ))?;
        let seq = self.tx.last_insert_rowid();
        for (ordinal, sequence) in row.edits.iter().enumerate() {
            let ordinal = i64::try_from(ordinal).map_err(|_| Refusal::new("value_out_of_range"))?;
            db(self.tx.execute(
                "INSERT INTO action_edits(action_seq,ordinal,history_sequence) VALUES (?1,?2,?3)",
                params![seq, ordinal, sequence],
            ))?;
        }
        Ok(seq)
    }

    /// The connection of this SQLite write transaction.
    pub fn connection(&self) -> &Connection {
        &self.tx
    }

    /// The applied rows of this file's `action_log` inside the transaction
    /// (`specs/ont/store-sql.md` R29); refused rows are not counted.
    pub fn action_count(&self) -> Result<usize, Refusal> {
        count_applied(&self.tx)
    }

    /// The greatest `seq` of an applied `action_log` row inside the
    /// transaction (`specs/ont/store-sql.md` R37): none when no action
    /// applied; refused rows are not read. Integers go through R21.
    pub fn last_applied_seq(&self) -> Result<Option<u64>, Refusal> {
        read_last_applied_seq(&self.tx)
    }

    /// The `action_log` row of `action_id` inside the transaction
    /// (`specs/ont/store-sql.md` R30).
    pub fn find_action(&self, action_id: &str) -> Result<Option<LoggedAction>, Refusal> {
        read_logged(&self.tx, action_id)
    }

    /// A read snapshot of another domain's file (`specs/ont/store-sql.md`
    /// R31): opened as [`crate::Store::reader`] and begun with this
    /// transaction's pin of that domain; this transaction's own domain, or a
    /// domain its set has no pin for, is `unknown_domain`.
    pub fn snapshot_of(&self, domain: &str) -> Result<Snapshot, Refusal> {
        let Some(pin) = self.set.pin(domain).filter(|_| domain != self.domain) else {
            return Err(Refusal::new("unknown_domain"));
        };
        let (connection, immutable) = open_reader_mode(self.dir, domain)?;
        Snapshot::begin(connection, domain, Some(pin), immutable)
    }

    /// Log one call of a function the latest install declares
    /// (`specs/ont/store-sql.md` R16); the answer is its `seq`. A function
    /// the install does not declare is `unknown_function`; a kind other than
    /// the declared one or a digest that is not 64 lowercase hex digits is
    /// `invalid_fn_call`. The row carries the transaction's pin; an answer
    /// is kept as compact JSON (keys sorted) up to
    /// [`MAX_LOGGED_ANSWER_BYTES`], its sha256 always. A repeated answer
    /// (`specs/ont/fn.md` R43) keeps only its digest: when the newest
    /// earlier answered row of the same `function` and `parameters_sha256`,
    /// whoever called, has the same `answer_sha256`, the row's `answer` is
    /// NULL; its text is the newest earlier row with that digest whose
    /// `answer` is not NULL.
    pub fn log_fn_call(&mut self, call: &FnCall) -> Result<i64, Refusal> {
        let Some(def) = self.schema.functions.get(&call.function) else {
            return Err(Refusal::new("unknown_function"));
        };
        if call.kind != def.kind.as_str()
            || !valid_digest(&call.text_sha256)
            || !valid_digest(&call.parameters_sha256)
        {
            return Err(Refusal::new("invalid_fn_call"));
        }
        let (outcome, code, answer, answer_sha256) = match &call.answer {
            Ok(v) => {
                let text = json_text(v)?;
                let digest = sha256_hex(text.as_bytes());
                let kept = (text.len() <= MAX_LOGGED_ANSWER_BYTES).then_some(text);
                let kept = match kept {
                    Some(text) if !self.repeats(call, &digest)? => Some(text),
                    _ => None,
                };
                ("answered", None, kept, Some(digest))
            }
            Err(c) => ("refused", Some(c.as_str()), None, None),
        };
        let action_seq = call.action_seq.map(to_i64).transpose()?;
        db(self.tx.execute(
            "INSERT INTO fn_calls(function,kind,schema_version,schema_sha256,text_sha256,actor,called_at,parameters_sha256,outcome,code,answer,answer_sha256,elapsed_ms,action_seq) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
            params![
                call.function,
                call.kind,
                to_i64(self.pin.version)?,
                self.pin.sha256,
                call.text_sha256,
                json_text(&call.actor)?,
                to_i64(call.called_at)?,
                call.parameters_sha256,
                outcome,
                code,
                answer,
                answer_sha256,
                to_i64(call.elapsed_ms)?,
                action_seq,
            ],
        ))?;
        Ok(self.tx.last_insert_rowid())
    }

    /// Whether `digest` is the `answer_sha256` of the newest earlier answered
    /// `fn_calls` row of the call's `function` and `parameters_sha256`, any
    /// actor (`specs/ont/fn.md` R43); the index `fn_calls_by_call` serves it.
    fn repeats(&self, call: &FnCall, digest: &str) -> Result<bool, Refusal> {
        let previous: Option<Option<String>> = db(self
            .tx
            .query_row(
                "SELECT answer_sha256 FROM fn_calls WHERE function=?1 AND parameters_sha256=?2 AND outcome='answered' ORDER BY seq DESC LIMIT 1",
                params![call.function, call.parameters_sha256],
                |r| r.get(0),
            )
            .optional())?;
        Ok(previous.flatten().as_deref() == Some(digest))
    }
}

/// Backend-agnostic write transaction on one domain (`specs/ont/store-sql.md` R42).
pub trait DomainWrite: DomainRead {
    type Snapshot: DomainRead;

    /// Open a step of the transaction (R40).
    fn begin_step(&mut self) -> Result<(), Refusal>;
    /// Close the open step (R40): keep its writes when `keep`, else roll them back.
    fn end_step(&mut self, keep: bool) -> Result<(), Refusal>;
    /// The schema set this transaction checks against.
    fn schema_set(&self) -> &SchemaSet;
    /// Append one edit; the answer is the history row's sequence (R13, R14).
    fn append(&mut self, edit: &Edit) -> Result<i64, Refusal>;
    /// Renew the head of an object in place (R38).
    fn renew(
        &mut self,
        object_type: &str,
        key: &str,
        observed_at: u64,
        fresh_until: u64,
    ) -> Result<(), Refusal>;
    /// Log one action, applied or refused; the answer is its `seq` (R15).
    fn log_action(&mut self, row: &ActionRow) -> Result<i64, Refusal>;
    /// Log one function call; the answer is its `seq` (R16).
    fn log_fn_call(&mut self, call: &FnCall) -> Result<i64, Refusal>;
    /// A read snapshot of another domain in this transaction's schema set (R31).
    fn snapshot_of(&self, domain: &str) -> Result<Self::Snapshot, Refusal>;
}

/// The reads of the transaction see its own appends (`specs/ont/store-sql.md` R28).
impl DomainRead for Write<'_> {
    fn head(&self, object_type: &str, key: &str) -> Result<Option<Head>, Refusal> {
        read_head(&self.tx, self.domain, object_type, key)
    }
    fn history(&self, object_type: &str, key: &str) -> Result<Vec<HistoryRow>, Refusal> {
        read_history(&self.tx, self.domain, object_type, key)
    }
    fn head_row(&self, head: &Head) -> Result<HistoryRow, Refusal> {
        read_head_row(&self.tx, self.domain, head)
    }
    fn heads_by_keys(&self, keys: &[(&str, &str)]) -> Result<Vec<HeadWithRow>, Refusal> {
        read_heads_by_keys(&self.tx, self.domain, keys)
    }
    fn head_access(&self, object_type: &str, key: &str) -> Result<Option<HeadAccess>, Refusal> {
        read_head_access(&self.tx, self.domain, object_type, key)
    }
    fn scan_heads(
        &self,
        object_type: &str,
        after_key: Option<&str>,
        limit: usize,
    ) -> Result<Vec<HeadAccess>, Refusal> {
        read_scan_heads(&self.tx, self.domain, object_type, after_key, limit)
    }
    fn live_keys(&self, object_type: &str, limit: usize) -> Result<Vec<String>, Refusal> {
        read_live_keys(&self.tx, object_type, limit)
    }
    fn object_view_page(
        &self,
        object_type: &str,
        after_key: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ObjectViewRow>, Refusal> {
        read_object_view_page(&self.tx, self.domain, object_type, after_key, limit)
    }
    fn latest_install_provenance(&self) -> Result<InstallProvenance, Refusal> {
        read_latest_install_provenance(&self.tx)
    }
    fn history_page(
        &self,
        before_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<HistoryRow>, Refusal> {
        read_history_page(&self.tx, self.domain, before_seq, limit)
    }
    fn action_log_page(
        &self,
        query: &ActionLogQuery,
        limit: usize,
    ) -> Result<Vec<AppliedAction>, Refusal> {
        read_action_log_page(&self.tx, query, limit)
    }
    fn refused_actions_page(
        &self,
        query: &RefusedActionsQuery,
        limit: usize,
    ) -> Result<Vec<RefusedAction>, Refusal> {
        read_refused_actions_page(&self.tx, query, limit)
    }
    fn types_read(
        &self,
        schema: &Schema,
        def: &FunctionDef,
    ) -> Result<BTreeSet<String>, SelectRefusal> {
        select_types(&self.tx, schema, def)
    }
    fn run_select(
        &self,
        schema: &Schema,
        def: &FunctionDef,
        args: &BTreeMap<String, Value>,
        now: u64,
    ) -> Result<SelectRows, SelectRefusal> {
        select_run(&self.tx, schema, def, args, now)
    }
    fn action_count(&self) -> Result<usize, Refusal> {
        Write::action_count(self)
    }
    fn find_action(&self, action_id: &str) -> Result<Option<LoggedAction>, Refusal> {
        Write::find_action(self, action_id)
    }
    fn last_applied_seq(&self) -> Result<Option<u64>, Refusal> {
        Write::last_applied_seq(self)
    }
}

impl DomainWrite for Write<'_> {
    type Snapshot = Snapshot;

    fn begin_step(&mut self) -> Result<(), Refusal> {
        Write::begin_step(self)
    }
    fn end_step(&mut self, keep: bool) -> Result<(), Refusal> {
        Write::end_step(self, keep)
    }
    fn schema_set(&self) -> &SchemaSet {
        Write::schema_set(self)
    }
    fn append(&mut self, edit: &Edit) -> Result<i64, Refusal> {
        Write::append(self, edit)
    }
    fn renew(
        &mut self,
        object_type: &str,
        key: &str,
        observed_at: u64,
        fresh_until: u64,
    ) -> Result<(), Refusal> {
        Write::renew(self, object_type, key, observed_at, fresh_until)
    }
    fn log_action(&mut self, row: &ActionRow) -> Result<i64, Refusal> {
        Write::log_action(self, row)
    }
    fn log_fn_call(&mut self, call: &FnCall) -> Result<i64, Refusal> {
        Write::log_fn_call(self, call)
    }
    fn snapshot_of(&self, domain: &str) -> Result<Self::Snapshot, Refusal> {
        Write::snapshot_of(self, domain)
    }
}

/// Checks (h) to (k) of an append, then its history row under
/// `schema_version` and its head; the answer is the row's sequence.
pub(crate) fn write_edit(
    tx: &Connection,
    domain: &str,
    edit: &Edit,
    schema_version: u64,
) -> Result<i64, Refusal> {
    let Edit {
        object_type,
        key,
        scope,
        observation,
        ingested_at,
    } = edit;
    // (h)
    let duplicate: bool = db(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM history WHERE type=?1 AND key=?2 AND revision=?3)",
        params![object_type, key, observation.revision],
        |r| r.get(0),
    ))?;
    if duplicate {
        return Err(Refusal::new("duplicate_revision"));
    }
    let head = read_head(tx, domain, object_type, key)?;
    // (i)
    if let Some(h) = &head
        && h.scope != *scope
    {
        return Err(Refusal::new("scope_conflict"));
    }
    // (j)
    let live = head.as_ref().filter(|h| !h.retracted);
    let order_ok = match live {
        None => observation.change == Change::Initial,
        Some(h) => {
            observation.change != Change::Initial
                && observation.supersedes.as_deref() == Some(h.revision.as_str())
        }
    };
    if !order_ok {
        return Err(Refusal::new("revision_conflict"));
    }
    // (k)
    if observation.change == Change::Refresh && live.is_some_and(|h| h.fields != observation.fields)
    {
        return Err(Refusal::violation(codes::REFRESH_FIELDS_DIFFER, "/fields"));
    }
    let empty = BTreeMap::new();
    let previous = live.map_or(&empty, |h| &h.fields);
    let delta = changes(previous, &observation.fields);
    let scope_json = serde_json::to_string(scope)
        .map_err(|_| Refusal::violation(codes::SCOPE_KEYS_MISMATCH, "/scope/keys"))?;
    db(tx.execute(
        "INSERT INTO history(type,key,revision,source_revision,observed_at,fresh_until,change,supersedes,coverage,fields,lineage,ingested_at,schema_version) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        params![
            object_type,
            key,
            observation.revision,
            observation.source_revision,
            to_i64(observation.observed_at)?,
            to_i64(observation.fresh_until)?,
            word(&observation.change)?,
            observation.supersedes,
            word(&observation.coverage)?,
            json_text(&delta)?,
            json_text(&observation.lineage)?,
            to_i64(*ingested_at)?,
            to_i64(schema_version)?,
        ],
    ))?;
    let sequence = tx.last_insert_rowid();
    db(tx.execute(
        "INSERT INTO heads(type,key,fields,revision,sequence,scope,retracted) VALUES (?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(type,key) DO UPDATE SET fields=excluded.fields,revision=excluded.revision,sequence=excluded.sequence,scope=excluded.scope,retracted=excluded.retracted",
        params![
            object_type,
            key,
            json_text(&observation.fields)?,
            observation.revision,
            sequence,
            scope_json,
            i64::from(observation.change == Change::Retraction),
        ],
    ))?;
    Ok(sequence)
}
