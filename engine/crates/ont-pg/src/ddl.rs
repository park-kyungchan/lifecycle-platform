//! The PostgreSQL 17 DDL of one domain (`specs/ont/store-pg.md` R9 to
//! R14): the tables of `schema.sql` in a schema of the domain, partial
//! expression indexes, extended statistics, owner-rights views, the two
//! time functions and the grants that leave a reader role the views only.
use ont_core::schema::{Cardinality, PropertyType, ScalarType, Schema, valid_name};
use ont_sql::Refusal;
use sha2::{Digest, Sha256};

/// The tables, the call index and the functions; `@S@` is the schema.
pub const TABLES: &str = include_str!("../schema.sql");
/// The base tables a reader may not read.
pub const BASE_TABLES: [&str; 6] = [
    "schema_installs",
    "history",
    "heads",
    "action_log",
    "action_edits",
    "fn_calls",
];
/// PostgreSQL's longest identifier, in bytes.
pub const MAX_IDENT_BYTES: usize = 63;
/// The most property expressions one `stat_ont_<type>` carries (with
/// `retracted`, PostgreSQL's limit of 8).
pub const MAX_STAT_EXPRESSIONS: usize = 6;
/// Property names that receive a partial expression index (as `ont-sql`).
const INDEXED_PROPERTY_NAMES: &[&str] = &[
    "status", "state", "detector", "role", "kind", "provider", "suite",
];

fn refusal() -> Refusal {
    Refusal {
        code: "store_failure",
        violations: Vec::new(),
    }
}

fn checked(name: &str) -> Result<&str, Refusal> {
    if valid_name(name) {
        Ok(name)
    } else {
        Err(refusal())
    }
}

/// An identifier PostgreSQL keeps whole: `name` itself when at most 63
/// bytes, else its first 46 bytes, `_` and 16 hex digits of its sha256.
pub fn pg_ident(name: &str) -> String {
    if name.len() <= MAX_IDENT_BYTES {
        return name.to_string();
    }
    let digest = Sha256::digest(name.as_bytes());
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("{}_{hex}", name.get(..46).unwrap_or(name))
}

/// `"name"` with `"` doubled.
pub fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn base(schema: &Schema, ty: &PropertyType) -> Option<ScalarType> {
    match ty {
        PropertyType::Scalar(s) => Some(*s),
        PropertyType::ValueType(v) => schema.value_types.get(&v.value_type).map(|d| d.base),
        _ => None,
    }
}

fn indexed(schema: &Schema, property: &str, ty: &PropertyType) -> bool {
    use ScalarType::{Boolean, Date, Timestamp};
    match ty {
        PropertyType::Scalar(Boolean | Timestamp | Date) | PropertyType::Ref(_) => true,
        PropertyType::ValueType(v) => {
            v.value_type == "utc_time"
                || INDEXED_PROPERTY_NAMES.contains(&property)
                || schema.value_types.get(&v.value_type).is_some_and(|d| {
                    d.enum_values.is_some() || matches!(d.base, Boolean | Timestamp | Date)
                })
        }
        PropertyType::Scalar(_) => INDEXED_PROPERTY_NAMES.contains(&property),
        PropertyType::Array(_) | PropertyType::Struct(_) => false,
    }
}

/// The view column of a property over `heads.fields` (R12): text in the
/// collation `"C"` (SQLite's BINARY order) for a string, decimal or date
/// base, `bigint` for integer and timestamp, 0 or 1 for boolean, `jsonb`
/// for a reference, an array or a struct.
pub fn column_expr(schema: &Schema, property: &str, ty: &PropertyType) -> String {
    let text = format!("(fields #>> '{{{property},value}}')");
    match base(schema, ty) {
        Some(ScalarType::Integer | ScalarType::Timestamp) => format!("CAST({text} AS bigint)"),
        Some(ScalarType::Boolean) => format!("CAST(CAST({text} AS boolean) AS integer)"),
        Some(_) => format!("({text} COLLATE \"C\")"),
        None => format!("(fields #> '{{{property},value}}')"),
    }
}

/// The names of the partial expression indexes (`idx_ont_<type>_<prop>`
/// and `idx_ont_<type>_<prop>_nk` for reference properties) and of the
/// statistics objects (`stat_ont_<type>`) the DDL of `schema` creates (R11),
/// in the order of [`install_ddl`].
pub fn derived_names(schema: &Schema) -> Result<(Vec<String>, Vec<String>), Refusal> {
    let (mut indexes, mut stats) = (Vec::new(), Vec::new());
    for (name, ty) in &schema.object_types {
        let name = checked(name)?;
        let mut has_indexed = false;
        for (property, def) in &ty.properties {
            let property = checked(property)?;
            if indexed(schema, property, &def.ty) {
                indexes.push(pg_ident(&format!("idx_ont_{name}_{property}")));
                if matches!(def.ty, PropertyType::Ref(_)) {
                    indexes.push(pg_ident(&format!("idx_ont_{name}_{property}_nk")));
                }
                has_indexed = true;
            }
        }
        // PG17 requires >= 2 expressions for multivariate statistics (retracted
        // plus at least one indexed property).
        if has_indexed {
            stats.push(pg_ident(&format!("stat_ont_{name}")));
        }
    }
    Ok((indexes, stats))
}

fn stat_priority(schema: &Schema, property: &str, ty: &PropertyType) -> u8 {
    if INDEXED_PROPERTY_NAMES.contains(&property) {
        0
    } else if matches!(
        ty,
        PropertyType::ValueType(v)
            if schema
                .value_types
                .get(&v.value_type)
                .is_some_and(|d| d.enum_values.is_some())
    ) {
        1
    } else {
        2
    }
}

/// Prefer `lz4` compression for `fields` (`jsonb`) when PG17 is built with
/// `--with-lz4`: ~2x faster decompression than `pglz` at ~3-5% size cost, a
/// lock-free no-op when `attcompression` is already `'l'`, and a silent no-op
/// if a build lacks `lz4`.
fn lz4_fields_stmt(pg_schema: &str, relname: &str) -> String {
    let s = quoted(pg_schema);
    let rel_q = quoted(relname);
    format!(
        "DO $ont$ BEGIN \
IF EXISTS (SELECT 1 FROM pg_catalog.pg_attribute a \
JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
WHERE n.nspname = '{pg_schema}' AND c.relname = '{relname}' \
AND a.attname = 'fields' AND a.attcompression <> 'l' AND NOT a.attisdropped) THEN \
ALTER TABLE {s}.{rel_q} ALTER COLUMN fields SET COMPRESSION lz4; \
END IF; \
EXCEPTION WHEN feature_not_supported THEN NULL; END $ont$"
    )
}

/// Deterministic comment tag identifying the exact prioritized expression list
/// of a `stat_ont_<type>` object so re-install drops and recreates stale ones.
fn stat_tag(on: &[String]) -> String {
    let joined = on.join(", ");
    let digest = Sha256::digest(joined.as_bytes());
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("ont-stat:{hex}")
}

/// The DDL of `schema` in the PostgreSQL schema `pg_schema`, one statement
/// an element, safe to run again (R9). A name that is not a schema name
/// is `store_failure`. With no `reader_role` no statement names a reader:
/// the revokes from `PUBLIC` stay and no grant is made (R14).
pub fn install_ddl(
    schema: &Schema,
    pg_schema: &str,
    reader_role: Option<&str>,
) -> Result<Vec<String>, Refusal> {
    let s = quoted(checked(pg_schema)?);
    let reader_raw = reader_role.map(checked).transpose()?;
    let reader = reader_raw.map(quoted);
    let mut out = vec![format!("CREATE SCHEMA IF NOT EXISTS {s}")];
    out.extend(
        TABLES
            .split(";\n")
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| t.replace("@S@", &s)),
    );
    // Refuse an existing unpartitioned heads heap before PARTITION OF fails
    // with a less clear 42809 error.
    out.push(format!(
        "DO $ont$ BEGIN \
IF EXISTS (SELECT 1 FROM pg_catalog.pg_class c \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
WHERE n.nspname = '{pg_schema}' AND c.relname = 'heads' AND c.relkind <> 'p') THEN \
RAISE EXCEPTION 'heads is not partitioned; re-sync schema {pg_schema}' USING ERRCODE = '42809'; \
END IF; END $ont$"
    ));
    out.push(lz4_fields_stmt(pg_schema, "heads"));
    out.push(format!(
        "CREATE TABLE IF NOT EXISTS {s}.heads_default PARTITION OF {s}.heads DEFAULT"
    ));
    let (mut partitions, mut indexes, mut stat_tags, mut tail) = (vec![], vec![], vec![], vec![]);
    let mut views = Vec::new();
    for (name, ty) in &schema.object_types {
        let name = checked(name)?;
        let part = pg_ident(&format!("heads_t_{name}"));
        let part_q = quoted(&part);
        partitions.push(format!(
            "CREATE TABLE IF NOT EXISTS {s}.{part_q} PARTITION OF {s}.heads FOR VALUES IN ('{name}')"
        ));
        partitions.push(lz4_fields_stmt(pg_schema, &part));
        let mut columns = vec![
            "key AS _key".to_string(),
            "revision AS _revision".to_string(),
            "sequence AS _sequence".to_string(),
            "scope AS _scope".to_string(),
        ];
        let mut stat_exprs: Vec<(u8, &str, String)> = Vec::new();
        for (property, def) in &ty.properties {
            let property = checked(property)?;
            let expr = column_expr(schema, property, &def.ty);
            columns.push(format!("{expr} AS {}", quoted(property)));
            if indexed(schema, property, &def.ty) {
                let idx = pg_ident(&format!("idx_ont_{name}_{property}"));
                tail.push(format!(
                    "CREATE INDEX IF NOT EXISTS {} ON {s}.{part_q} (({expr})) WHERE NOT retracted",
                    quoted(&idx)
                ));
                indexes.push(idx);
                if matches!(def.ty, PropertyType::Ref(_)) {
                    let nk_idx = pg_ident(&format!("idx_ont_{name}_{property}_nk"));
                    tail.push(format!(
                        "CREATE INDEX IF NOT EXISTS {} ON {s}.{part_q} (({expr} #>> '{{native_key}}')) WHERE NOT retracted",
                        quoted(&nk_idx)
                    ));
                    indexes.push(nk_idx);
                }
                stat_exprs.push((
                    stat_priority(schema, property, &def.ty),
                    property,
                    format!("({expr})"),
                ));
            }
        }
        // One kind, mcv (R11): with ndistinct and dependencies the ANALYZE
        // of a schema with many types runs for minutes. `type` is constant
        // inside a LIST partition, so omit it from the statistics list; emit
        // only when at least one indexed property exists so PG17 receives >= 2
        // expressions (`retracted` + >= 1 property). Prioritize high-frequency
        // selector columns (`INDEXED_PROPERTY_NAMES`, then enums) because PG17
        // ignores `pg_statistic` on partial expression indexes during `eqsel`.
        if !stat_exprs.is_empty() {
            let stat = pg_ident(&format!("stat_ont_{name}"));
            let stat_q = quoted(&stat);
            stat_exprs.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
            stat_exprs.truncate(MAX_STAT_EXPRESSIONS);
            let on: Vec<String> = ["retracted".to_string()]
                .into_iter()
                .chain(stat_exprs.into_iter().map(|(_, _, e)| e))
                .collect();
            let tag = stat_tag(&on);
            tail.push(format!(
                "CREATE STATISTICS IF NOT EXISTS {s}.{stat_q} (mcv) ON {} FROM {s}.{part_q}",
                on.join(", ")
            ));
            tail.push(format!("COMMENT ON STATISTICS {s}.{stat_q} IS '{tag}'"));
            stat_tags.push((stat, tag));
        }
        let view = pg_ident(&format!("object_{name}"));
        tail.push(format!(
            "CREATE VIEW {s}.{} WITH (security_invoker = false) AS SELECT {} FROM {s}.{part_q} WHERE type = '{name}' AND NOT retracted",
            quoted(&view),
            columns.join(", ")
        ));
        views.push(view);
    }
    for (name, link) in &schema.link_types {
        let view = pg_ident(&format!("link_{}", checked(name)?));
        let (from, via) = (checked(&link.from)?, checked(&link.via)?);
        let from_part = quoted(&pg_ident(&format!("heads_t_{from}")));
        let body = match link.cardinality {
            Cardinality::ManyToOne => format!(
                "SELECT key AS _from_key, fields #>> '{{{via},value,object_type}}' AS _to_type, fields #>> '{{{via},value,native_key}}' AS _to_key FROM {s}.{from_part} WHERE type = '{from}' AND NOT retracted AND jsonb_typeof(fields #> '{{{via},value}}') = 'object'"
            ),
            Cardinality::ManyToMany => format!(
                "SELECT h.key AS _from_key, j.value #>> '{{object_type}}' AS _to_type, j.value #>> '{{native_key}}' AS _to_key FROM {s}.{from_part} AS h CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(h.fields #> '{{{via},value}}') = 'array' THEN h.fields #> '{{{via},value}}' ELSE '[]'::jsonb END) AS j(value) WHERE h.type = '{from}' AND NOT h.retracted"
            ),
        };
        tail.push(format!(
            "CREATE VIEW {s}.{} WITH (security_invoker = false) AS {body}",
            quoted(&view)
        ));
        views.push(view);
    }
    out.extend(partitions);
    out.push(cleanup(pg_schema, &indexes, &stat_tags));
    out.extend(tail);
    let bases: Vec<String> = BASE_TABLES.iter().map(|t| format!("{s}.{t}")).collect();
    let functions = format!("{s}.ont_day(bigint), {s}.ont_minutes(bigint, bigint)");
    let from = match &reader {
        Some(reader) => format!("PUBLIC, {reader}"),
        None => "PUBLIC".to_string(),
    };
    out.extend([
        format!("REVOKE ALL ON ALL TABLES IN SCHEMA {s} FROM PUBLIC"),
        format!("REVOKE ALL ON TABLE {} FROM {from}", bases.join(", ")),
        format!("REVOKE ALL ON ALL SEQUENCES IN SCHEMA {s} FROM {from}"),
        format!("REVOKE CREATE ON SCHEMA {s} FROM {from}"),
        format!("REVOKE ALL ON FUNCTION {functions} FROM PUBLIC"),
    ]);
    let (Some(reader_raw), Some(reader)) = (reader_raw, reader) else {
        return Ok(out);
    };
    out.push(format!(
        "DO $ont$ DECLARE r record; BEGIN \
FOR r IN SELECT c.relname FROM pg_catalog.pg_inherits i \
JOIN pg_catalog.pg_class p ON p.oid = i.inhparent \
JOIN pg_catalog.pg_class c ON c.oid = i.inhrelid \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
WHERE n.nspname = '{pg_schema}' AND p.relnamespace = n.oid AND p.relname = 'heads' AND c.relispartition LOOP \
EXECUTE format('REVOKE ALL ON TABLE %I.%I FROM %I', '{pg_schema}', r.relname, '{reader_raw}'); \
END LOOP; END $ont$"
    ));
    out.extend([
        format!("GRANT USAGE ON SCHEMA {s} TO {reader}"),
        format!("GRANT EXECUTE ON FUNCTION {functions} TO {reader}"),
    ]);
    if !views.is_empty() {
        let list: Vec<String> = views.iter().map(|v| format!("{s}.{}", quoted(v))).collect();
        out.push(format!("GRANT SELECT ON {} TO {reader}", list.join(", ")));
    }
    Ok(out)
}

/// One `DO` block (R13): drop every `object_` and `link_` view of the
/// schema, every `idx_ont_` index whose name the schema no longer gives or
/// that is attached to the parent `heads` table instead of a partition,
/// and every `stat_ont_` statistics object whose name it no longer gives,
/// whose kinds hold ndistinct (`d`) or dependencies (`f`), that is bound
/// to the parent `heads` table, or whose `ont-stat:` comment tag does not
/// match the current prioritized expression list, so that the
/// `CREATE STATISTICS IF NOT EXISTS` after it makes the object anew with
/// the one kind mcv and current expression order on its partition.
/// Partitions (`heads_t_*` and `heads_default`) are never dropped (R13).
fn cleanup(pg_schema: &str, indexes: &[String], stat_tags: &[(String, String)]) -> String {
    let array = |names: &[String]| {
        let items: Vec<String> = names.iter().map(|n| format!("'{n}'")).collect();
        format!("ARRAY[{}]::text[]", items.join(","))
    };
    let stat_names: Vec<String> = stat_tags.iter().map(|(n, _)| n.clone()).collect();
    let tag_values: Vec<String> = stat_tags.iter().map(|(_, t)| t.clone()).collect();
    format!(
        "DO $ont$ DECLARE r record; BEGIN \
FOR r IN SELECT c.relname, c.relkind FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
WHERE n.nspname = '{pg_schema}' AND ((c.relkind = 'v' AND (c.relname LIKE 'object\\_%' OR c.relname LIKE 'link\\_%')) \
OR (c.relkind IN ('i', 'I') AND c.relname LIKE 'idx\\_ont\\_%' AND (c.relname <> ALL ({}) OR EXISTS (SELECT 1 FROM pg_catalog.pg_index ix JOIN pg_catalog.pg_class t ON t.oid = ix.indrelid WHERE ix.indexrelid = c.oid AND t.relname = 'heads')))) LOOP \
IF r.relkind = 'v' THEN EXECUTE format('DROP VIEW %I.%I', '{pg_schema}', r.relname); \
ELSE EXECUTE format('DROP INDEX %I.%I', '{pg_schema}', r.relname); END IF; END LOOP; \
FOR r IN SELECT x.stxname FROM pg_catalog.pg_statistic_ext x JOIN pg_catalog.pg_namespace n ON n.oid = x.stxnamespace \
WHERE n.nspname = '{pg_schema}' AND x.stxname LIKE 'stat\\_ont\\_%' \
AND (x.stxname <> ALL ({}) OR 'd' = ANY (x.stxkind) OR 'f' = ANY (x.stxkind) OR EXISTS (SELECT 1 FROM pg_catalog.pg_class t WHERE t.oid = x.stxrelid AND t.relname = 'heads') \
OR NOT EXISTS (SELECT 1 FROM unnest({}, {}) AS want(name, tag) WHERE want.name = x.stxname AND want.tag = pg_catalog.obj_description(x.oid, 'pg_statistic_ext'))) LOOP \
EXECUTE format('DROP STATISTICS %I.%I', '{pg_schema}', r.stxname); END LOOP; END $ont$",
        array(indexes),
        array(&stat_names),
        array(&stat_names),
        array(&tag_values),
    )
}
