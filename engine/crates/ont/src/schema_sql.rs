//! `schema plan` and `schema install` on the second store core
//! (`specs/ont/schema-plan.md` R12 to R15): the plan of a candidate schema
//! as JSON or a Markdown table, and the install it gates, with the
//! installer's identity, the accepting request and the backup kept until
//! the next install.
use crate::backend::Store;
use crate::schema::{
    CommitInstallRequest, InstallRequest, candidate_domain, check_outcome, check_provenance,
    others_for, read_schema_file, schema_input_refusal,
};
use crate::{Answer, Context, Failure, Refusal, pin_json};
use ont_core::schema::Schema;
use ont_sql::{Install, Plan, StoreBackend};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The two forms of `schema install`.
pub(crate) enum InstallForm {
    File(InstallRequest),
    Commit(CommitInstallRequest),
}

const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

fn remove_with_sidecars(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in SIDECARS {
        let _ = std::fs::remove_file(sidecar(path, suffix));
    }
}

/// Whether the path or one of its sidecars is there, a link counted (R15).
fn found_with_sidecars(path: &Path) -> bool {
    let exists = |p: &Path| std::fs::symlink_metadata(p).is_ok();
    exists(path) || SIDECARS.iter().any(|s| exists(&sidecar(path, s)))
}

/// A refusal of `ont-sql` to a schema command: `schema_violation` with the
/// input feedback of the present core and the violations,
/// `install_requires_commit` at `--sql-store` (R14), any other as the
/// second core's reads answer it.
#[track_caller]
pub(crate) fn refused(bytes: &[u8], e: ont_sql::Refusal) -> Failure {
    match e.code {
        "schema_violation" => schema_input_refusal(bytes, &e.violations)
            .with("violations", json!(e.violations))
            .into(),
        "install_requires_commit" => Refusal::input(
            "install_requires_commit",
            "--sql-store",
            "a domain installed from a commit takes schema install --from CHECKOUT --commit SHA --path PATH",
        )
        .into(),
        "store_commit_unknown" => Refusal::new("store_commit_unknown")
            .with(
                "hint",
                json!(
                    "The schema install may be recorded. Check the installed version with ont describe or ont schema plan before repeating."
                ),
            )
            .into(),
        _ => crate::sql::sql_err(e),
    }
}

/// The answer of `schema plan`: the plan's JSON with `status` and
/// `plan_sha256` (R12).
fn plan_answer(plan: &Plan) -> Value {
    let mut value = plan.to_value();
    if let Value::Object(map) = &mut value {
        map.insert("status".into(), json!("ok"));
        map.insert("plan_sha256".into(), json!(plan.sha256()));
    }
    value
}

/// `schema check FILE` on an `ont-sql` directory: checks against installed
/// domains when `dir` exists, never creating or writing anything.
pub(crate) fn check(file: &Path, dir: &Path) -> Result<Answer, Failure> {
    let bytes = read_schema_file(file)?;
    let store_exists = dir.exists();
    let (others, against) = if store_exists {
        let store = crate::sql::open_read_only(dir)?;
        let set = store.schema_set();
        (
            others_for(set, &candidate_domain(&bytes)),
            set.pins().keys().cloned().collect(),
        )
    } else {
        (std::collections::BTreeSet::new(), Vec::new())
    };
    check_outcome(&bytes, &others, against, store_exists)
}

/// `ont --sql-store DIR schema plan FILE` (R12): reads FILE, opens DIR and
/// answers the plan; writes nothing.
pub(crate) fn plan(file: &Path, dir: &Path) -> Result<Answer, Failure> {
    let bytes = read_schema_file(file)?;
    let store = crate::sql::open_read_only(dir)?;
    let plan = store.plan_schema(&bytes).map_err(|e| refused(&bytes, e))?;
    Ok(Answer::Plain(plan_answer(&plan)))
}

/// The breaking changes a refused install names (R13): each with its kind, its
/// pointer and the number of heads it touches.
fn breaking_changes(plan: &Plan) -> Value {
    plan.changes
        .iter()
        .filter(|c| c.breaking)
        .map(|c| json!({"kind": c.kind, "pointer": c.pointer, "heads": c.heads}))
        .collect()
}

/// The Markdown table of a plan's answer (R12), each line ending in a
/// newline.
pub(crate) fn plan_markdown(plan: &Value) -> String {
    let text = |v: Option<&Value>| match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => "none".to_string(),
        Some(other) => other.to_string(),
    };
    let yes = |v: Option<&Value>| {
        if v.and_then(Value::as_bool) == Some(true) {
            "yes"
        } else {
            "no"
        }
    };
    let version = |side: &str| text(plan.get(side).and_then(|p| p.get("version")));
    let mut out = format!(
        "# Schema plan of {}: version {} to {}\n\n",
        text(plan.get("domain")),
        version("from"),
        version("to")
    );
    out.push_str("| kind | pointer | breaking | heads | migration |\n");
    out.push_str("| --- | --- | --- | --- | --- |\n");
    for change in plan
        .get("changes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let migration = change
            .get("migration")
            .and_then(Value::as_u64)
            .map_or_else(|| "none".to_string(), |i| format!("/migrations/{i}"));
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            text(change.get("kind")),
            text(change.get("pointer")),
            yes(change.get("breaking")),
            text(change.get("heads")),
            migration
        ));
    }
    let uncovered = plan
        .get("uncovered")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    out.push_str(&format!(
        "\nbreaking: {}\nuncovered: {uncovered}\nplan_sha256: {}\n",
        yes(plan.get("breaking")),
        text(plan.get("plan_sha256"))
    ));
    out
}

/// 1 to 128 of `[A-Za-z0-9._:-]`, the first alphanumeric.
fn valid_request_key(key: &str) -> bool {
    key.len() <= 128
        && key
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

/// The private target of the backup before an install (R15):
/// `<canonical dir>/backup/.install-<pid>-<domain>.sqlite`, the directory
/// made or narrowed to 0700.
fn backup_target(store: &Store, domain: &str) -> Result<PathBuf, Failure> {
    let dir = crate::backup::backup_dir(store.dir().join("backup"))?;
    Ok(dir.join(format!(".install-{}-{domain}.sqlite", std::process::id())))
}

/// After a committed install with a verified copy: the copy in mode 0600
/// replaces `<domain>-install.sqlite` (R15); the answer is whether it did.
fn keep_backup(target: &Path, kept: &Path) -> bool {
    let kept_ok = std::fs::set_permissions(target, std::fs::Permissions::from_mode(0o600)).is_ok()
        && {
            for suffix in SIDECARS {
                let _ = std::fs::remove_file(sidecar(kept, suffix));
            }
            std::fs::rename(target, kept).is_ok()
        };
    remove_with_sidecars(target);
    kept_ok
}

/// `ont --sql-store DIR schema install FILE | --from CHECKOUT --commit SHA
/// --path PATH [--accepted-by KEY]` (R13 to R15).
pub(crate) fn install(
    ctx: &Context,
    form: &InstallForm,
    accepted_by: Option<&str>,
    dir: &Path,
) -> Result<Answer, Failure> {
    crate::refuse_read_only(ctx)?;
    if matches!(form, InstallForm::File(_)) && crate::schema::install_requires_commit(dir) {
        return Err(Refusal::input(
            "install_requires_commit",
            "--store",
            "default store schema install requires a merged commit",
        )
        .into());
    }
    if let InstallForm::File(req) = form {
        check_provenance(req)?;
    }
    if let Some(key) = accepted_by
        && !valid_request_key(key)
    {
        return Err(crate::usage::invalid(
            "--accepted-by",
            "KEY: 1-128 of [A-Za-z0-9._:-], first alphanumeric",
        )
        .into());
    }
    if let Some(role) = &ctx.role
        && !crate::action::valid_actor_field(role)
    {
        return Err(crate::action::invalid_actor_field("/role").into());
    }
    let (bytes, source_repository, source_commit, source_path) = match form {
        InstallForm::File(req) => (
            read_schema_file(&req.file)?,
            req.source_repository.clone(),
            req.source_commit.clone(),
            None,
        ),
        InstallForm::Commit(req) => {
            let got = crate::gitread::read_schema(&req.checkout, &req.commit, &req.path)?;
            (
                got.bytes,
                Some(got.repository),
                Some(req.commit.clone()),
                Some(req.path.clone()),
            )
        }
    };
    let mut store = crate::sql::open(dir)?;
    // Cutover / soak freeze guards run on both backends before any DDL or backup file.
    store.check_not_frozen()?;
    let candidate_domain = Schema::parse(&bytes).ok().map(|s| s.domain);
    store.check_schema_not_frozen(candidate_domain.as_deref())?;
    let identity = crate::principal::engine_identity()?;
    // Taken before the commit: nothing after the install can fail the
    // answer of a committed install.
    let revision = crate::principal::fresh_revision()?;
    let install = Install {
        installed_at: ctx.now,
        source_repository,
        source_commit,
        source_path,
        principal: Some(identity.principal),
        host: Some(identity.host),
        role: ctx.role.clone(),
        client: Some("cli".to_string()),
        plan_sha256: None,
        request: accepted_by.map(str::to_string),
    };
    // Only a SQLite domain file is copied before its install; PG17 backups are pg_dump's outside the engine.
    let domain = candidate_domain.filter(|d| store.domains().contains(&d.as_str()));
    let target = match &domain {
        Some(d) if !store.is_pg() => Some(backup_target(&store, d)?),
        _ => None,
    };
    // A target or sidecar there before the install is left as found (R15).
    let found = target.as_deref().is_some_and(found_with_sidecars);
    let planned = match store.install_planned(&bytes, &install, target.as_deref()) {
        Ok(planned) => planned,
        Err(e) => {
            if let Some(target) = &target
                && !found
            {
                remove_with_sidecars(target);
            }
            let plan = matches!(
                e.code,
                "migration_missing" | "breaking_change_has_heads" | "plan_not_accepted"
            )
            .then(|| store.plan_schema(&bytes).ok())
            .flatten();
            return Err(match (refused(&bytes, e), plan) {
                (Failure::Refused(r), Some(plan)) => r
                    .with("plan_sha256", json!(plan.sha256()))
                    .with("uncovered", json!(plan.uncovered))
                    .with("breaking_changes", breaking_changes(&plan))
                    .into(),
                (failure, _) => failure,
            });
        }
    };
    let backup = match (&target, &domain) {
        (Some(target), Some(d)) if planned.changed && planned.backed_up => {
            let name = format!("{d}-install.sqlite");
            keep_backup(target, &store.dir().join("backup").join(&name))
                .then(|| dir.join("backup").join(name).display().to_string())
        }
        (Some(target), _) => {
            if !found {
                remove_with_sidecars(target);
            }
            None
        }
        _ => None,
    };
    let pin = &planned.pin;
    // M-2: CLI post-commit hook for PG domains (separate direct connection,
    // strictly outside the install transaction). Never fatal to the already-
    // committed schema install; surfaced explicitly in the answer payload.
    let engine_indexes = store.domain_ddl_target(&pin.domain).map(|ddl_target| {
        match ont_pg::reconcile_engine_indexes_online(
            &ddl_target,
            ont_pg::ReconcileOptions::from_env(),
        ) {
            Ok(v) => v,
            Err(e) => json!({
                "status": "deferred",
                "code": e.code,
                "message": e.message,
            }),
        }
    });
    let mut result = json!({
        "domain": pin.domain,
        "previous_version": planned.plan.from.as_ref().map(|f| f.version),
        "version": pin.version,
        "pin": pin_json(pin),
        "changed": planned.changed,
        "backup": backup,
        "source_repository": install.source_repository,
        "source_commit": install.source_commit,
        "source_path": install.source_path,
        "breaking": planned.plan.breaking,
        "plan_sha256": planned.plan.sha256(),
        "accepted_by": accepted_by,
        "migrated": planned.migrated,
    });
    if let (Some(idx), Some(obj)) = (engine_indexes, result.as_object_mut()) {
        obj.insert("engine_indexes".to_string(), idx);
    }
    Ok(Answer::Enveloped {
        pins: store.schema_set().pins().clone(),
        revision,
        result,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_gives_schema_install_hint_for_store_commit_unknown() {
        let failure = refused(
            &[],
            ont_sql::Refusal {
                code: "store_commit_unknown",
                violations: vec![],
            },
        );
        match failure {
            Failure::Refused(r) => {
                assert_eq!(r.code, "store_commit_unknown");
                let hint = r.extra.get("hint").and_then(Value::as_str);
                assert!(hint.is_some_and(|h| h.contains("ont describe")), "{hint:?}");
                assert!(hint.is_some_and(|h| !h.contains("request_id")), "{hint:?}");
                assert!(hint.is_some_and(|h| !h.contains("ont log")), "{hint:?}");
            }
            Failure::Internal(i) => panic!("{i:?}"),
        }
    }
}
