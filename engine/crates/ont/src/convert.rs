//! `store convert DIR` (`specs/ont/convert.md`): build the second core's files,
//! one a domain, from a store file of the present form, read in one snapshot
//! and never written. Objects of types no latest install declares go to
//! `archive.jsonl`. Everything is written under `<parent>/.<name>.converting`,
//! counted back, and renamed to DIR at the end.
use crate::refusal::{open_store, st};
use crate::{Answer, Context, Failure, Internal, Refusal};
use ont_core::schema::{SchemaPin, SchemaSet};
use ont_core::{Change, Id, Namespace, Observation, Scope};
use ont_sql::rusqlite::{self, Connection, OpenFlags, params};
use ont_sql::{CarriedAction, CarriedEdit, CarriedInstall, Edit, Install};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// `store convert DIR`: `target` is DIR.
#[derive(Debug, Clone)]
pub struct ConvertRequest {
    pub target: PathBuf,
}

const BUSY_TIMEOUT: Duration = Duration::from_secs(10);
const ARCHIVE: &str = "archive.jsonl";

/// An internal `store_failure` located where the macro is written.
macro_rules! failure {
    () => {
        Failure::Internal(crate::internal!("store_failure"))
    };
}
/// A result of the source's SQLite: SQLITE_BUSY is `store_busy`, any other
/// error an internal `store_failure` located here.
macro_rules! q {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(e) => return Err(source_error(&e, crate::internal!("store_failure"))),
        }
    };
}
/// Any other result: an error is an internal `store_failure` located here.
macro_rules! ok {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(_) => return Err(failure!()),
        }
    };
}

fn source_error(e: &rusqlite::Error, internal: Internal) -> Failure {
    match e {
        rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::DatabaseBusy => {
            Refusal::new("store_busy").into()
        }
        _ => Failure::Internal(internal),
    }
}

/// `convert_row_refused`: a reason, a domain and an object type, never a
/// key, revision, id or field.
fn row_refused(reason: &str, domain: Option<&str>, object_type: Option<&str>) -> Failure {
    Refusal::new("convert_row_refused")
        .with("reason", json!(reason))
        .with("domain", json!(domain))
        .with("object_type", json!(object_type))
        .into()
}

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}
fn nonempty_or_dot(path: Option<&Path>) -> Option<&Path> {
    path.map(|p| {
        if p.as_os_str().is_empty() {
            Path::new(".")
        } else {
            p
        }
    })
}

/// One install row of the source.
struct SourceInstall {
    version: u64,
    sha256: String,
    bytes: Vec<u8>,
    installed_at: u64,
    source_repository: Option<String>,
    source_commit: Option<String>,
    source_path: Option<String>,
}
/// One `objects` row of the source, its scope decoded.
struct SourceObject {
    id: Id,
    scope: Scope,
    head: String,
}
/// One `observations` row of the source, its payload decoded and checked.
struct SourceRow {
    observation: Observation,
    ingested_at: u64,
    schema_domain: String,
    schema_version: u64,
}
/// One `action_log` row of the source.
struct SourceAction {
    seq: u64,
    action_id: String,
    action_type: String,
    domain: String,
    schema_domain: String,
    schema_version: u64,
    actor: Value,
    submitted_at: u64,
    parameters: Value,
    basis: Value,
    edits: Value,
    outcome: String,
}

/// Counts by name; a zero is never a member.
type Counts = BTreeMap<String, u64>;

fn add(counts: &mut Counts, name: &str, n: u64) {
    if n > 0 {
        *counts.entry(name.to_string()).or_insert(0) += n;
    }
}

/// The counts of one side.
#[derive(Default, PartialEq, Debug)]
struct Side {
    objects: Counts,
    observations: Counts,
    schema_installs: Counts,
    actions: u64,
    last_action_seq: Option<u64>,
}

/// What the conversion wrote, counted back.
struct Built {
    target: Side,
    archive_objects: Counts,
    archive_observations: Counts,
    unlinked: usize,
    oversized: u64,
}

/// Convert the store `ctx.store` (a copy, never the default store) into DIR.
pub fn convert(ctx: &Context, req: &ConvertRequest) -> Result<Answer, Failure> {
    crate::refuse_read_only(ctx)?;
    if crate::schema::install_requires_commit(&ctx.store) {
        return Err(Refusal::input(
            "convert_default_store",
            "--store",
            "convert a copy: ont backup, then --store the copy",
        )
        .into());
    }
    let target = req.target.as_path();
    let Some(Component::Normal(name)) = target.components().next_back() else {
        return Err(crate::usage::invalid("DIR", "a path whose last component is a name").into());
    };
    let parent = nonempty_or_dot(target.parent()).unwrap_or(Path::new("."));
    let grandparent = nonempty_or_dot(parent.parent()).unwrap_or(parent);
    if is_link(parent) || is_link(grandparent) {
        return Err(Refusal::input(
            "store_path_is_symlink",
            "DIR",
            "the parent of DIR and its parent must not be symbolic links",
        )
        .into());
    }
    if !std::fs::metadata(parent).is_ok_and(|m| m.is_dir()) {
        return Err(Refusal::new("store_not_found")
            .with("path", json!(parent.display().to_string()))
            .into());
    }
    if std::fs::symlink_metadata(target).is_ok() {
        return Err(Refusal::input(
            "convert_target_exists",
            "DIR",
            "a path where nothing exists",
        )
        .into());
    }
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(".converting");
    let tmp = parent.join(tmp_name);
    if std::fs::symlink_metadata(&tmp).is_ok() {
        return Err(Refusal::input(
            "convert_in_progress",
            "DIR",
            "another conversion into DIR has begun or was left; remove its .converting directory",
        )
        .into());
    }
    let set = {
        let mut store = open_store(&ctx.store, false)?;
        st!(store.schema_set()).clone()
    };
    let source = open_source(&ctx.store)?;
    let read = read_source(&source, &set)?;
    if std::fs::DirBuilder::new().mode(0o700).create(&tmp).is_err() {
        return Err(failure!());
    }
    let built = match build(&tmp, source, &set, &read) {
        Ok(built) => built,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
    };
    if std::fs::rename(&tmp, target).is_err() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(failure!());
    }
    let synced = std::fs::File::open(parent).and_then(|d| d.sync_all());
    if synced.is_err() {
        return Err(failure!());
    }
    Ok(Answer::Plain(answer(&read.counts, &built)))
}

/// The answer line: counts only.
fn answer(source: &Side, built: &Built) -> Value {
    let side = |s: &Side| {
        json!({
            "objects": s.objects,
            "observations": s.observations,
            "schema_installs": s.schema_installs,
            "actions": s.actions,
            "last_action_seq": s.last_action_seq,
        })
    };
    let mut target = side(&built.target);
    target["domains"] = json!(built.target.schema_installs.keys().collect::<Vec<_>>());
    json!({
        "status": "ok",
        "source": side(source),
        "target": target,
        "archive": {
            "objects": built.archive_objects,
            "observations": built.archive_observations,
        },
        "unlinked_edits": built.unlinked,
        "oversized_observations": built.oversized,
    })
}

/// The source file opened read-only, without the create flag and without
/// following a link at its name, in one DEFERRED transaction.
fn open_source(store: &Path) -> Result<Connection, Failure> {
    let parent = nonempty_or_dot(store.parent()).unwrap_or(Path::new("."));
    let parent = ok!(std::fs::canonicalize(parent));
    let Some(name) = store.file_name() else {
        return Err(failure!());
    };
    let connection = q!(Connection::open_with_flags(
        parent.join(name),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    ));
    q!(connection.busy_timeout(BUSY_TIMEOUT));
    q!(connection.execute_batch("PRAGMA query_only=1; BEGIN DEFERRED;"));
    Ok(connection)
}

/// What the snapshot holds besides the observations, which are read per
/// object while the files are built.
struct Read {
    installs: BTreeMap<String, Vec<SourceInstall>>,
    objects: Vec<SourceObject>,
    actions: Vec<SourceAction>,
    counts: Side,
}

fn to_u64(v: i64) -> Result<u64, Failure> {
    u64::try_from(v).map_err(|_| failure!())
}
fn decode<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T, Failure> {
    serde_json::from_str(raw).map_err(|_| failure!())
}

fn read_source(c: &Connection, set: &SchemaSet) -> Result<Read, Failure> {
    // The latest install of each domain must be the set's pin.
    let mut stmt = q!(c.prepare(
        "SELECT domain,version,sha256 FROM schema_installs s WHERE version=(SELECT max(version) FROM schema_installs WHERE domain=s.domain) ORDER BY domain"
    ));
    let rows = q!(stmt.query_map([], |r| Ok((
        r.get::<_, String>(0)?,
        r.get::<_, i64>(1)?,
        r.get::<_, String>(2)?
    ))));
    let mut latest = BTreeMap::new();
    for row in rows {
        let (domain, version, sha256) = q!(row);
        latest.insert(
            domain.clone(),
            SchemaPin {
                domain,
                version: to_u64(version)?,
                sha256,
            },
        );
    }
    drop(stmt);
    if &latest != set.pins() {
        return Err(Refusal::new("store_busy").into());
    }
    let mut has_path = false;
    let mut stmt = q!(c.prepare("PRAGMA table_info(schema_installs)"));
    let columns = q!(stmt.query_map([], |r| r.get::<_, String>(1)));
    for column in columns {
        has_path |= q!(column) == "source_path";
    }
    drop(stmt);
    let sql = if has_path {
        "SELECT domain,version,sha256,bytes,installed_at,source_repository,source_commit,source_path FROM schema_installs ORDER BY domain,version"
    } else {
        "SELECT domain,version,sha256,bytes,installed_at,source_repository,source_commit,NULL FROM schema_installs ORDER BY domain,version"
    };
    let mut counts = Side::default();
    let mut installs: BTreeMap<String, Vec<SourceInstall>> = BTreeMap::new();
    let mut stmt = q!(c.prepare(sql));
    let rows = q!(stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Vec<u8>>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, Option<String>>(7)?,
        ))
    }));
    for row in rows {
        let (domain, version, sha256, bytes, installed_at, repository, commit, path) = q!(row);
        add(&mut counts.schema_installs, &domain, 1);
        installs.entry(domain).or_default().push(SourceInstall {
            version: to_u64(version)?,
            sha256,
            bytes,
            installed_at: to_u64(installed_at)?,
            source_repository: repository,
            source_commit: commit,
            source_path: path,
        });
    }
    drop(stmt);
    let mut objects = Vec::new();
    let mut stmt = q!(c.prepare(
        "SELECT object_type,instance,account,native_key,scope,head FROM objects ORDER BY object_type,instance,account,native_key"
    ));
    let rows = q!(stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
        ))
    }));
    for row in rows {
        let (object_type, instance, account, native_key, scope, head) = q!(row);
        let scope: Scope = decode(&scope)?;
        if scope.validate().is_err() {
            return Err(failure!());
        }
        add(&mut counts.objects, &object_type, 1);
        objects.push(SourceObject {
            id: Id {
                object_type,
                namespace: Namespace { instance, account },
                native_key,
            },
            scope,
            head,
        });
    }
    drop(stmt);
    let mut stmt = q!(c.prepare(
        "SELECT object_type,count(*) FROM observations GROUP BY object_type ORDER BY object_type"
    ));
    let rows = q!(stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))));
    for row in rows {
        let (object_type, n) = q!(row);
        add(&mut counts.observations, &object_type, to_u64(n)?);
    }
    drop(stmt);
    let mut actions = Vec::new();
    let mut stmt = q!(c.prepare(
        "SELECT seq,action_id,action_type,domain,schema_domain,schema_version,actor,submitted_at,parameters,basis,edits,outcome FROM action_log ORDER BY seq"
    ));
    let rows = q!(stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, i64>(7)?,
            r.get::<_, String>(8)?,
            r.get::<_, String>(9)?,
            r.get::<_, String>(10)?,
            r.get::<_, String>(11)?,
        ))
    }));
    for row in rows {
        let (
            seq,
            action_id,
            action_type,
            domain,
            schema_domain,
            schema_version,
            actor,
            submitted_at,
            parameters,
            basis,
            edits,
            outcome,
        ) = q!(row);
        let seq = to_u64(seq)?;
        counts.actions += 1;
        counts.last_action_seq = Some(counts.last_action_seq.map_or(seq, |l| l.max(seq)));
        actions.push(SourceAction {
            seq,
            action_id,
            action_type,
            domain,
            schema_domain,
            schema_version: to_u64(schema_version)?,
            actor: decode(&actor)?,
            submitted_at: to_u64(submitted_at)?,
            parameters: decode(&parameters)?,
            basis: decode(&basis)?,
            edits: decode(&edits)?,
            outcome,
        });
    }
    drop(stmt);
    Ok(Read {
        installs,
        objects,
        actions,
        counts,
    })
}

/// An object's observations by ordinal, each decoded and checked against its
/// row; the last must be the object's head and every pin must have its row.
fn read_rows(
    c: &Connection,
    object: &SourceObject,
    installs: &BTreeMap<String, Vec<SourceInstall>>,
) -> Result<Vec<SourceRow>, Failure> {
    let id = &object.id;
    let mut stmt = q!(c.prepare_cached(
        "SELECT revision,payload,ingested_at,schema_domain,schema_version,change_kind FROM observations WHERE object_type=?1 AND instance=?2 AND account=?3 AND native_key=?4 ORDER BY ordinal"
    ));
    let rows = q!(stmt.query_map(
        params![
            id.object_type,
            id.namespace.instance,
            id.namespace.account,
            id.native_key
        ],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
            ))
        }
    ));
    let mut out = Vec::new();
    for row in rows {
        let (revision, payload, ingested_at, schema_domain, schema_version, change_kind) = q!(row);
        let observation: Observation = decode(&payload)?;
        if observation.validate().is_err()
            || observation.revision != revision
            || serde_json::to_value(&observation.change).ok() != Some(Value::String(change_kind))
        {
            return Err(failure!());
        }
        let schema_version = to_u64(schema_version)?;
        let pinned = installs
            .get(&schema_domain)
            .is_some_and(|list| list.iter().any(|i| i.version == schema_version));
        if !pinned {
            return Err(failure!());
        }
        out.push(SourceRow {
            observation,
            ingested_at: to_u64(ingested_at)?,
            schema_domain,
            schema_version,
        });
    }
    if out.last().map(|r| &r.observation.revision) != Some(&object.head) {
        return Err(failure!());
    }
    Ok(out)
}

/// Write the domain files and the archive under `tmp`, then count them back.
fn build(tmp: &Path, source: Connection, set: &SchemaSet, read: &Read) -> Result<Built, Failure> {
    let mut sql = match ont_sql::Store::open(tmp) {
        Ok(store) => store,
        Err(_) => return Err(failure!()),
    };
    let mut unlinked = 0;
    let mut oversized = 0;
    for (domain, installs) in &read.installs {
        let schema = ok!(set.schema(domain).ok_or(()));
        let carried: Vec<CarriedInstall> = installs
            .iter()
            .map(|i| CarriedInstall {
                version: i.version,
                sha256: i.sha256.clone(),
                bytes: i.bytes.clone(),
                install: Install {
                    installed_at: i.installed_at,
                    source_repository: i.source_repository.clone(),
                    source_commit: i.source_commit.clone(),
                    source_path: i.source_path.clone(),
                    ..Install::default()
                },
            })
            .collect();
        let objects: Vec<&SourceObject> = read
            .objects
            .iter()
            .filter(|o| set.schema_of(&o.id.object_type).map(|s| &s.domain) == Some(domain))
            .collect();
        // A refusal or failure of this side, kept while `carry` rolls back.
        let mut stopped: Option<Failure> = None;
        let mut at: Option<&str> = None;
        let abort = || ont_sql::Refusal {
            code: "convert_stopped",
            violations: Vec::new(),
        };
        let carried_out = sql.carry(domain, &carried, |c| {
            let mut linked_out = 0;
            let mut too_large = 0;
            for object in &objects {
                let ty = object.id.object_type.as_str();
                at = Some(ty);
                if object.id.namespace != schema.namespace {
                    stopped = Some(row_refused("namespace_mismatch", Some(domain), Some(ty)));
                    return Err(abort());
                }
                let rows = match read_rows(&source, object, &read.installs) {
                    Ok(rows) => rows,
                    Err(e) => {
                        stopped = Some(e);
                        return Err(abort());
                    }
                };
                for row in rows {
                    if row.schema_domain != *domain {
                        stopped = Some(row_refused("domain_mismatch", Some(domain), Some(ty)));
                        return Err(abort());
                    }
                    if ont_core::observation_payload(&row.observation).is_err() {
                        too_large += 1;
                    }
                    c.edit(&CarriedEdit {
                        edit: Edit {
                            object_type: object.id.object_type.clone(),
                            key: object.id.native_key.clone(),
                            scope: object.scope.clone(),
                            observation: row.observation,
                            ingested_at: row.ingested_at,
                        },
                        schema_version: row.schema_version,
                    })?;
                }
                let head = c.head(ty, &object.id.native_key)?;
                if head.map(|h| h.revision).as_ref() != Some(&object.head) {
                    stopped = Some(failure!());
                    return Err(abort());
                }
            }
            at = None;
            for action in read.actions.iter().filter(|a| a.domain == *domain) {
                if action.schema_domain != action.domain || action.outcome != "applied" {
                    stopped = Some(row_refused("invalid_action_row", Some(domain), None));
                    return Err(abort());
                }
                linked_out += c.action(&CarriedAction {
                    seq: action.seq,
                    action_id: action.action_id.clone(),
                    action_type: action.action_type.clone(),
                    schema_version: action.schema_version,
                    actor: action.actor.clone(),
                    submitted_at: action.submitted_at,
                    parameters: action.parameters.clone(),
                    basis: action.basis.clone(),
                    edits: action.edits.clone(),
                })?;
            }
            Ok((linked_out, too_large))
        });
        match carried_out {
            Ok((n, large)) => {
                unlinked += n;
                oversized += large;
            }
            Err(e) => {
                if let Some(f) = stopped {
                    return Err(f);
                }
                if e.code == "store_failure" {
                    return Err(failure!());
                }
                return Err(row_refused(e.code, Some(domain), at));
            }
        }
    }
    let (archive_objects, archive_observations) = write_archive(tmp, &source, set, read)?;
    // Close the source and the new files, so the WAL is checkpointed.
    drop(source);
    drop(sql);
    let target = count_back(tmp)?;
    let mut types: BTreeSet<&String> = read.counts.objects.keys().collect();
    types.extend(read.counts.observations.keys());
    types.extend(target.objects.keys());
    types.extend(target.observations.keys());
    types.extend(archive_objects.keys());
    types.extend(archive_observations.keys());
    let get = |m: &Counts, t: &String| m.get(t).copied().unwrap_or(0);
    let equal = types.iter().all(|t| {
        get(&read.counts.objects, t) == get(&target.objects, t) + get(&archive_objects, t)
            && get(&read.counts.observations, t)
                == get(&target.observations, t) + get(&archive_observations, t)
    }) && read.counts.schema_installs == target.schema_installs
        && read.counts.actions == target.actions
        && read.counts.last_action_seq == target.last_action_seq;
    if !equal {
        return Err(Failure::Internal(crate::internal!(
            "convert_count_mismatch"
        )));
    }
    Ok(Built {
        target,
        archive_objects,
        archive_observations,
        unlinked,
        oversized,
    })
}

/// `archive.jsonl`: one line an object whose type no latest install declares.
fn write_archive(
    tmp: &Path,
    source: &Connection,
    set: &SchemaSet,
    read: &Read,
) -> Result<(Counts, Counts), Failure> {
    let mut file = ok!(std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(tmp.join(ARCHIVE)));
    let mut objects = Counts::new();
    let mut observations = Counts::new();
    for object in &read.objects {
        if set.schema_of(&object.id.object_type).is_some() {
            continue;
        }
        let rows = read_rows(source, object, &read.installs)?;
        let retracted = rows
            .last()
            .is_some_and(|r| r.observation.change == Change::Retraction);
        let mut list = Vec::new();
        for row in &rows {
            let Some(install) = read
                .installs
                .get(&row.schema_domain)
                .and_then(|l| l.iter().find(|i| i.version == row.schema_version))
            else {
                return Err(failure!());
            };
            list.push(json!({
                "observation": row.observation,
                "ingested_at": row.ingested_at,
                "schema_pin": SchemaPin {
                    domain: row.schema_domain.clone(),
                    version: row.schema_version,
                    sha256: install.sha256.clone(),
                },
            }));
        }
        let line = json!({
            "id": object.id,
            "scope": object.scope,
            "head": object.head,
            "retracted": retracted,
            "observations": list,
        });
        let mut text = ok!(serde_json::to_string(&line));
        text.push('\n');
        ok!(file.write_all(text.as_bytes()));
        add(&mut objects, &object.id.object_type, 1);
        add(
            &mut observations,
            &object.id.object_type,
            ok!(u64::try_from(rows.len())),
        );
    }
    ok!(file.sync_all());
    Ok((objects, observations))
}

/// Open the written files again and count heads, history rows, installs and
/// actions; every connection is closed before the answer.
fn count_back(tmp: &Path) -> Result<Side, Failure> {
    let store = match ont_sql::Store::open(tmp) {
        Ok(store) => store,
        Err(_) => return Err(failure!()),
    };
    let mut side = Side::default();
    for domain in store.domains() {
        let reader = match store.reader(domain) {
            Ok(reader) => reader,
            Err(_) => return Err(failure!()),
        };
        for (table, counts) in [
            ("heads", &mut side.objects),
            ("history", &mut side.observations),
        ] {
            let mut stmt = ok!(reader.prepare(&format!(
                "SELECT type,count(*) FROM {table} GROUP BY type ORDER BY type"
            )));
            let rows =
                ok!(stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))));
            for row in rows {
                let (ty, n) = ok!(row);
                add(counts, &ty, to_u64(n)?);
            }
        }
        let installs: i64 =
            ok!(reader.query_row("SELECT count(*) FROM schema_installs", [], |r| r.get(0)));
        add(&mut side.schema_installs, domain, to_u64(installs)?);
        let (n, last): (i64, Option<i64>) = ok!(reader.query_row(
            "SELECT count(*),max(seq) FROM action_log",
            [],
            |r| Ok((r.get(0)?, r.get(1)?))
        ));
        side.actions += to_u64(n)?;
        if let Some(last) = last {
            let last = to_u64(last)?;
            side.last_action_seq = Some(side.last_action_seq.map_or(last, |l| l.max(last)));
        }
        drop(reader);
    }
    drop(store);
    Ok(side)
}
