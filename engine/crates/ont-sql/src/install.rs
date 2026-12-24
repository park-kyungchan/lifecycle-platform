//! Schema installs: the install row, the domain's file on its first install,
//! and the SQL views an install makes.
use crate::{
    Refusal, SCHEMA, SIDECARS, Store, db, is_link, open_new, other_types, refresh, sidecar, to_i64,
};
use ont_core::schema::{
    Cardinality, CheckedSchema, PropertyType, ScalarType, Schema, SchemaPin, valid_name,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::collections::BTreeSet;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// Property names that are commonly filtered in SQL views and receive an
/// automatic partial expression index when backed by a scalar or value type.
const INDEXED_PROPERTY_NAMES: &[&str] = &[
    "status", "state", "detector", "role", "kind", "provider", "suite",
];

fn should_index_property(schema: &Schema, property: &str, ty: &PropertyType) -> bool {
    match ty {
        PropertyType::Scalar(ScalarType::Boolean | ScalarType::Timestamp | ScalarType::Date) => {
            true
        }
        PropertyType::Ref(_) => true,
        PropertyType::ValueType(vt_ref) => {
            if vt_ref.value_type == "utc_time" || INDEXED_PROPERTY_NAMES.contains(&property) {
                return true;
            }
            schema
                .value_types
                .get(&vt_ref.value_type)
                .is_some_and(|vt| {
                    vt.enum_values.is_some()
                        || matches!(
                            vt.base,
                            ScalarType::Boolean | ScalarType::Timestamp | ScalarType::Date
                        )
                })
        }
        PropertyType::Scalar(_) => INDEXED_PROPERTY_NAMES.contains(&property),
        PropertyType::Array(_) | PropertyType::Struct(_) => false,
    }
}

/// Who installed a schema and from where; recorded on the install row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Install {
    pub installed_at: u64,
    pub source_repository: Option<String>,
    pub source_commit: Option<String>,
    pub source_path: Option<String>,
    pub principal: Option<String>,
    pub host: Option<String>,
    pub role: Option<String>,
    pub client: Option<String>,
    pub plan_sha256: Option<String>,
    pub request: Option<String>,
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// A name put into SQL text must be a schema name (`[a-z][a-z0-9_]*`).
fn sql_name(name: &str) -> Result<&str, Refusal> {
    if valid_name(name) {
        Ok(name)
    } else {
        Err(Refusal::store_failure())
    }
}

/// Drop every `object_` and `link_` view and stale `idx_ont_` expression
/// index, then create the schema's views and partial expression indexes.
pub(crate) fn replace_views(tx: &Connection, schema: &Schema) -> Result<(), Refusal> {
    let mut stmt = db(tx.prepare(
        "SELECT name FROM sqlite_schema WHERE type='view' AND (substr(name,1,7)='object_' OR substr(name,1,5)='link_')",
    ))?;
    let names = db(stmt.query_map([], |r| r.get::<_, String>(0)))?;
    let mut old = Vec::new();
    for name in names {
        old.push(db(name)?);
    }
    drop(stmt);
    for name in old {
        db(tx.execute_batch(&format!("DROP VIEW {};", quoted(&name))))?;
    }
    let mut idx_stmt = db(tx.prepare(
        "SELECT name FROM sqlite_schema WHERE type='index' AND substr(name,1,8)='idx_ont_'",
    ))?;
    let idx_names = db(idx_stmt.query_map([], |r| r.get::<_, String>(0)))?;
    let mut old_indexes = Vec::new();
    for name in idx_names {
        old_indexes.push(db(name)?);
    }
    drop(idx_stmt);
    for name in old_indexes {
        db(tx.execute_batch(&format!("DROP INDEX {};", quoted(&name))))?;
    }
    let mut created_indexes = BTreeSet::new();
    for (name, ty) in &schema.object_types {
        let name = sql_name(name)?;
        let mut columns = vec![
            "key AS _key".to_string(),
            "revision AS _revision".to_string(),
            "sequence AS _sequence".to_string(),
            "scope AS _scope".to_string(),
        ];
        for (property, def) in &ty.properties {
            let property = sql_name(property)?;
            columns.push(format!(
                "json_extract(fields,'$.{property}.value') AS {}",
                quoted(property)
            ));
            if should_index_property(schema, property, &def.ty) {
                let idx_name = format!("idx_ont_{name}_{property}");
                if created_indexes.insert(idx_name.clone()) {
                    // `heads` is `WITHOUT ROWID` with `PRIMARY KEY(type, key)`, so
                    // SQLite appends `(type, key)` to the index entry. Scoping the
                    // partial index to `WHERE type='{name}' AND retracted=0` avoids
                    // cross-type write amplification and lets SQLite choose the
                    // expression index on `object_<type>` queries immediately
                    // without requiring `ANALYZE`.
                    db(tx.execute_batch(&format!(
                        "CREATE INDEX IF NOT EXISTS {} ON heads(json_extract(fields,'$.{property}.value')) WHERE type='{name}' AND retracted=0;",
                        quoted(&idx_name),
                    )))?;
                }
            }
        }
        db(tx.execute_batch(&format!(
            "CREATE VIEW {} AS SELECT {} FROM heads WHERE type='{name}' AND retracted=0;",
            quoted(&format!("object_{name}")),
            columns.join(", ")
        )))?;
    }
    for (name, link) in &schema.link_types {
        let view = quoted(&format!("link_{}", sql_name(name)?));
        let from = sql_name(&link.from)?;
        let via = sql_name(&link.via)?;
        let sql = match link.cardinality {
            Cardinality::ManyToOne => format!(
                "CREATE VIEW {view} AS SELECT key AS _from_key, json_extract(fields,'$.{via}.value.object_type') AS _to_type, json_extract(fields,'$.{via}.value.native_key') AS _to_key FROM heads WHERE type='{from}' AND retracted=0 AND json_type(fields,'$.{via}.value')='object';"
            ),
            Cardinality::ManyToMany => format!(
                "CREATE VIEW {view} AS SELECT heads.key AS _from_key, json_extract(j.value,'$.object_type') AS _to_type, json_extract(j.value,'$.native_key') AS _to_key FROM heads, json_each(heads.fields,'$.{via}.value') AS j WHERE heads.type='{from}' AND heads.retracted=0;"
            ),
        };
        db(tx.execute_batch(&sql))?;
    }
    Ok(())
}

/// The views and expression indexes of the latest installed schema, for a file whose tables were
/// filled from elsewhere (an export from PostgreSQL, `specs/ont/store-pg.md` R41). Without them a
/// function of kind `sql` is refused, and no install of the same bytes makes them. A file without an
/// install is left as it is.
pub fn restore_views(tx: &Connection) -> Result<(), Refusal> {
    let latest: Option<Vec<u8>> = db(tx
        .query_row(
            "SELECT bytes FROM schema_installs ORDER BY version DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional())?;
    match latest {
        Some(bytes) => {
            let schema = Schema::parse(&bytes).map_err(|_| Refusal::store_failure())?;
            replace_views(tx, &schema)
        }
        None => Ok(()),
    }
}

/// Inside the install transaction: a no-op for the latest install's bytes,
/// `schema_version_conflict` for a version not above it, else the row and
/// the views. The answer is the pin the domain holds after it.
pub(crate) fn install_in(
    tx: &Connection,
    bytes: &[u8],
    checked: &CheckedSchema,
    install: &Install,
) -> Result<(SchemaPin, bool), Refusal> {
    let pin = checked.pin();
    let latest: Option<(i64, String)> = db(tx
        .query_row(
            "SELECT version,sha256 FROM schema_installs ORDER BY version DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional())?;
    if let Some((version, sha256)) = latest {
        if sha256 == pin.sha256 {
            return Ok((pin.clone(), false));
        }
        if to_i64(pin.version)? <= version {
            return Err(Refusal::new("schema_version_conflict"));
        }
    }
    db(tx.execute(
        "INSERT INTO schema_installs(version,sha256,bytes,installed_at,source_repository,source_commit,source_path,principal,host,role,client,plan_sha256,request) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        params![
            to_i64(pin.version)?,
            pin.sha256.to_ascii_lowercase(),
            bytes,
            to_i64(install.installed_at)?,
            install.source_repository,
            install.source_commit,
            install.source_path,
            install.principal,
            install.host,
            install.role,
            install.client,
            install.plan_sha256,
            install.request,
        ],
    ))?;
    replace_views(tx, checked.schema())?;
    Ok((pin.clone(), true))
}

fn remove_with_sidecars(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in SIDECARS {
        let _ = std::fs::remove_file(sidecar(path, suffix));
    }
}

impl Store {
    /// Install a schema into its domain's file, creating the file on the
    /// domain's first install; no plan and no gate (`specs/ont/store-sql.md`
    /// R17), under the directory lock of `specs/ont/schema-plan.md` R10.
    pub fn install_schema(
        &mut self,
        bytes: &[u8],
        install: &Install,
    ) -> Result<SchemaPin, Refusal> {
        if self.read_only {
            return Err(Refusal::store_failure());
        }
        let candidate = Schema::parse(bytes).map(|s| s.domain).unwrap_or_default();
        let _lock = self.lock_for_install(&candidate)?;
        let checked = Schema::check_bytes(bytes, &other_types(&self.set, &candidate))
            .map_err(Refusal::schema)?;
        let next = self
            .set
            .with_domain(checked.clone())
            .map_err(Refusal::schema)?;
        let domain = checked.pin().domain.clone();
        if !self.files.contains_key(&domain) {
            return self.install_first(bytes, &checked, install, next);
        }
        let Store { files, set, .. } = self;
        let connection = files.get_mut(&domain).ok_or_else(Refusal::store_failure)?;
        let tx = db(connection.transaction_with_behavior(TransactionBehavior::Immediate))?;
        let next = match refresh(&tx, &domain, set)? {
            Some(fresh) => fresh
                .with_domain(checked.clone())
                .map_err(Refusal::schema)?,
            None => next,
        };
        let (pin, _) = install_in(&tx, bytes, &checked, install)?;
        db(tx.commit())?;
        *set = next;
        Ok(pin)
    }

    pub(crate) fn install_first(
        &mut self,
        bytes: &[u8],
        checked: &CheckedSchema,
        install: &Install,
        next: ont_core::schema::SchemaSet,
    ) -> Result<SchemaPin, Refusal> {
        let domain = checked.pin().domain.clone();
        let (connection, (pin, _)) =
            self.create_domain_file(&domain, |tx| install_in(tx, bytes, checked, install))?;
        self.files.insert(domain, connection);
        self.set = next;
        Ok(pin)
    }

    /// Create a domain's file as its first install does: an invalid name is
    /// `store_failure`, a link at the file or at a sidecar
    /// `store_path_is_symlink` (the link is left); the file
    /// is made exclusively with mode 0600, then configured, then its tables
    /// are made and `f` runs in the same IMMEDIATE transaction, which commits
    /// when `f` returns `Ok`. On any failure after the creation the file and
    /// its sidecars are removed.
    pub(crate) fn create_domain_file<T>(
        &self,
        domain: &str,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, Refusal>,
    ) -> Result<(Connection, T), Refusal> {
        if !valid_name(domain) {
            return Err(Refusal::store_failure());
        }
        let path = self.domain_path(domain);
        if is_link(&path) || SIDECARS.iter().any(|s| is_link(&sidecar(&path, s))) {
            return Err(Refusal::new("store_path_is_symlink"));
        }
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|_| Refusal::store_failure())?;
        let created = (|| {
            let mut connection = open_new(&path)?;
            let tx = db(connection.transaction_with_behavior(TransactionBehavior::Immediate))?;
            db(tx.execute_batch(SCHEMA))?;
            let out = f(&tx)?;
            db(tx.commit())?;
            Ok::<_, Refusal>((connection, out))
        })();
        if created.is_err() {
            remove_with_sidecars(&path);
        }
        created
    }
}
