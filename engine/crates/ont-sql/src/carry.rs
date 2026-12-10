//! Carrying a domain's records from another core into a new file
//! (`specs/ont/store-sql.md` R22 to R25): every install as it was, each
//! history row under its own pin, and each action with its own `seq`.
use crate::install::{Install, replace_views};
use crate::read::{Head, read_head};
use crate::write::{Edit, write_edit};
use crate::{Refusal, Store, db, esc, other_types, to_i64};
use ont_core::schema::{Schema, codes};
use ont_core::{Change, Id, Scope};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::collections::BTreeSet;

/// One install row to carry: `bytes` and `sha256` are written as given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CarriedInstall {
    pub version: u64,
    pub sha256: String,
    pub bytes: Vec<u8>,
    pub install: Install,
}

/// One edit to carry, under the install `schema_version` it was written under.
#[derive(Debug, Clone, PartialEq)]
pub struct CarriedEdit {
    pub edit: Edit,
    pub schema_version: u64,
}

/// One applied action to carry, with its own `seq`.
#[derive(Debug, Clone, PartialEq)]
pub struct CarriedAction {
    pub seq: u64,
    pub action_id: String,
    pub action_type: String,
    pub schema_version: u64,
    pub actor: Value,
    pub submitted_at: u64,
    pub parameters: Value,
    pub basis: Value,
    pub edits: Value,
}

/// The handle of one IMMEDIATE transaction on a domain's new file.
pub struct Carry<'a> {
    tx: &'a Connection,
    domain: &'a str,
    schema: &'a Schema,
    versions: BTreeSet<u64>,
}

fn json_text(value: &Value) -> Result<String, Refusal> {
    serde_json::to_string(value).map_err(|_| Refusal::store_failure())
}

impl Store {
    /// Create `domain`'s file with every install of `installs` and run `f` in
    /// the same IMMEDIATE transaction; commit when `f` returns `Ok`. On any
    /// refusal no file is left. The directory lock of
    /// `specs/ont/schema-plan.md` R10 is taken first and held to the answer.
    pub fn carry<T>(
        &mut self,
        domain: &str,
        installs: &[CarriedInstall],
        f: impl FnOnce(&mut Carry<'_>) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        if self.read_only {
            return Err(Refusal::store_failure());
        }
        let _lock = self.lock_for_install(domain)?;
        if self.files.contains_key(domain) {
            return Err(Refusal::new("domain_exists"));
        }
        let ascending = installs
            .iter()
            .zip(installs.iter().skip(1))
            .all(|(a, b)| a.version < b.version);
        let Some(last) = installs.last().filter(|_| ascending) else {
            return Err(Refusal::new("schema_version_conflict"));
        };
        let checked = Schema::check_installed_bytes(&last.bytes, &other_types(&self.set, domain))
            .map_err(Refusal::schema)?;
        let pin = checked.pin();
        if pin.domain != domain || pin.version != last.version || pin.sha256 != last.sha256 {
            return Err(Refusal::new("schema_pin_mismatch"));
        }
        let next = self
            .set
            .with_domain(checked.clone())
            .map_err(Refusal::schema)?;
        let schema = checked.schema();
        let versions: BTreeSet<u64> = installs.iter().map(|i| i.version).collect();
        let (connection, out) = self.create_domain_file(domain, |tx| {
            for i in installs {
                db(tx.execute(
                    "INSERT INTO schema_installs(version,sha256,bytes,installed_at,source_repository,source_commit,source_path,principal,host,role,client,plan_sha256,request) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
                    params![
                        to_i64(i.version)?,
                        i.sha256,
                        i.bytes,
                        to_i64(i.install.installed_at)?,
                        i.install.source_repository,
                        i.install.source_commit,
                        i.install.source_path,
                        i.install.principal,
                        i.install.host,
                        i.install.role,
                        i.install.client,
                        i.install.plan_sha256,
                        i.install.request,
                    ],
                ))?;
            }
            replace_views(tx, schema)?;
            let mut carry = Carry {
                tx,
                domain,
                schema,
                versions,
            };
            f(&mut carry)
        })?;
        self.files.insert(domain.to_string(), connection);
        self.set = next;
        Ok(out)
    }
}

impl Carry<'_> {
    /// An object's head as this transaction sees it.
    pub fn head(&self, object_type: &str, key: &str) -> Result<Option<Head>, Refusal> {
        read_head(self.tx, self.domain, object_type, key)
    }

    /// Carry one edit under its own install: its history row and its head;
    /// the answer is the row's sequence.
    pub fn edit(&mut self, e: &CarriedEdit) -> Result<i64, Refusal> {
        let CarriedEdit {
            edit,
            schema_version,
        } = e;
        let Edit {
            object_type,
            key,
            scope,
            observation,
            ..
        } = edit;
        let schema = self.schema;
        // 1
        if !self.versions.contains(schema_version) {
            return Err(Refusal::new("unknown_schema_version"));
        }
        // 2
        let id = Id {
            object_type: object_type.clone(),
            namespace: schema.namespace.clone(),
            native_key: key.clone(),
        };
        id.validate().map_err(|_| Refusal::new("invalid_request"))?;
        // 3
        if observation.change == Change::Initial && observation.supersedes.is_some() {
            return Err(Refusal::violation(
                codes::INVALID_CHANGE_KIND,
                "/supersedes",
            ));
        }
        // 4
        observation
            .validate()
            .map_err(|_| Refusal::new("invalid_evidence"))?;
        // 5
        if !schema.object_types.contains_key(object_type) {
            return Err(Refusal::violation(
                codes::UNKNOWN_TYPE,
                format!("/object_types/{}", esc(object_type)),
            ));
        }
        // 6
        let Scope::Domain { domain, .. } = scope else {
            return Err(Refusal::violation(codes::SCOPE_DOMAIN_MISMATCH, "/scope"));
        };
        if scope.validate().is_err() {
            return Err(Refusal::violation(codes::SCOPE_DOMAIN_MISMATCH, "/scope"));
        }
        if domain != self.domain {
            return Err(Refusal::violation(
                codes::SCOPE_DOMAIN_MISMATCH,
                "/scope/domain",
            ));
        }
        // 7
        if observation.change == Change::Backfill {
            return Err(Refusal::violation(codes::INVALID_CHANGE_KIND, "/change"));
        }
        // 8: (h) to (k) of `Write::append`, then the rows.
        write_edit(self.tx, self.domain, edit, *schema_version)
    }

    /// Carry one applied action with its own `seq`, linking each edit whose
    /// history row is in this file; the answer is the number of edits not linked.
    pub fn action(&mut self, a: &CarriedAction) -> Result<usize, Refusal> {
        if !self.versions.contains(&a.schema_version) {
            return Err(Refusal::new("unknown_schema_version"));
        }
        let last: Option<i64> = db(self
            .tx
            .query_row("SELECT max(seq) FROM action_log", [], |r| r.get(0))
            .optional())?
        .flatten();
        let seq = to_i64(a.seq)?;
        if a.seq == 0 || last.is_some_and(|l| seq <= l) {
            return Err(Refusal::new("invalid_action_row"));
        }
        let Value::Array(items) = &a.edits else {
            return Err(Refusal::new("invalid_action_row"));
        };
        let mut edits = Vec::new();
        for item in items {
            let Value::Object(map) = item else {
                return Err(Refusal::new("invalid_action_row"));
            };
            let id: Option<Id> = map
                .get("id")
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            let revision = map.get("revision").and_then(Value::as_str);
            let (Some(id), Some(revision)) = (id, revision) else {
                return Err(Refusal::new("invalid_action_row"));
            };
            edits.push((id, revision));
        }
        let duplicate: bool = db(self.tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM action_log WHERE action_id=?1)",
            params![a.action_id],
            |r| r.get(0),
        ))?;
        if duplicate {
            return Err(Refusal::new("duplicate_action_id"));
        }
        let mut links = Vec::new();
        let mut seen = BTreeSet::new();
        let mut unlinked = 0;
        for (ordinal, (id, revision)) in edits.iter().enumerate() {
            let found: Option<i64> = if id.namespace == self.schema.namespace {
                db(self
                    .tx
                    .query_row(
                        "SELECT sequence FROM history WHERE type=?1 AND key=?2 AND revision=?3",
                        params![id.object_type, id.native_key, revision],
                        |r| r.get(0),
                    )
                    .optional())?
            } else {
                None
            };
            let Some(sequence) = found else {
                unlinked += 1;
                continue;
            };
            let logged: bool = db(self.tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM action_edits WHERE history_sequence=?1)",
                params![sequence],
                |r| r.get(0),
            ))?;
            if logged || !seen.insert(sequence) {
                return Err(Refusal::new("unknown_edit"));
            }
            let ordinal = i64::try_from(ordinal).map_err(|_| Refusal::new("value_out_of_range"))?;
            links.push((ordinal, sequence));
        }
        db(self.tx.execute(
            "INSERT INTO action_log(seq,action_id,action_type,domain,schema_domain,schema_version,actor,submitted_at,parameters,basis,edits,outcome,code,failed,request_id,elapsed_ms,functions) VALUES (?1,?2,?3,?4,?4,?5,?6,?7,?8,?9,?10,'applied',NULL,NULL,NULL,NULL,'[]')",
            params![
                seq,
                a.action_id,
                a.action_type,
                self.domain,
                to_i64(a.schema_version)?,
                json_text(&a.actor)?,
                to_i64(a.submitted_at)?,
                json_text(&a.parameters)?,
                json_text(&a.basis)?,
                json_text(&a.edits)?,
            ],
        ))?;
        for (ordinal, sequence) in links {
            db(self.tx.execute(
                "INSERT INTO action_edits(action_seq,ordinal,history_sequence) VALUES (?1,?2,?3)",
                params![seq, ordinal, sequence],
            ))?;
        }
        Ok(unlinked)
    }
}
