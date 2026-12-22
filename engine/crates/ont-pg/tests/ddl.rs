//! The DDL of a domain (`specs/ont/store-pg.md` R9 to R14): the text of
//! the statements of a synthetic schema and of the corpus and work schemas.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use ont_core::schema::Schema;
use ont_pg::ddl::{MAX_IDENT_BYTES, derived_names, pg_ident};
use ont_pg::install_ddl;
use serde_json::json;
use std::path::Path;

fn desk() -> Schema {
    let v = json!({"format":"ontology-schema/v1","domain":"desk","version":1,
        "namespace":{"instance":"test","account":"root"},
        "value_types":{"task_status":{"base":"string","enum":["open","done"]}},
        "object_types":{
            "desk_task":{"owner":"ontology","primary_key":{"from":"$action_id"},
                "properties":{"title":{"type":"string","required":true},
                    "minutes":{"type":"integer","required":true},
                    "due":{"type":"timestamp","required":true},
                    "urgent":{"type":"boolean","required":false},
                    "status":{"type":{"value_type":"task_status"},"required":true},
                    "owner":{"type":{"ref":"desk_person"},"required":false},
                    "helpers":{"type":{"array":{"ref":"desk_person"}},"required":false}}},
            "desk_person":{"owner":"ontology","primary_key":{"from":"$action_id"},
                "properties":{"name":{"type":"string","required":true}}}},
        "link_types":{
            "task_owner":{"from":"desk_task","via":"owner","to":"desk_person","cardinality":"many_to_one",
                "names":{"forward":"owner","reverse":"tasks"}},
            "task_helpers":{"from":"desk_task","via":"helpers","to":"desk_person","cardinality":"many_to_many",
                "names":{"forward":"helpers","reverse":"helping"}}}});
    Schema::parse(v.to_string().as_bytes()).unwrap()
}

fn repo_schema(name: &str) -> Schema {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../ontology")
        .join(name);
    Schema::parse(&std::fs::read(path).unwrap()).unwrap()
}

fn find<'a>(ddl: &'a [String], prefix: &str) -> &'a str {
    ddl.iter()
        .find(|s| s.starts_with(prefix))
        .unwrap_or_else(|| panic!("no statement {prefix}"))
}

// spec: specs/ont/store-pg.md#R9
#[test]
fn checks_names_and_is_deterministic_and_rerunnable() {
    let schema = desk();
    let ddl = install_ddl(&schema, "scratch", "ont_desk", Some("ont_reader")).unwrap();
    assert_eq!(
        ddl,
        install_ddl(&schema, "scratch", "ont_desk", Some("ont_reader")).unwrap()
    );
    for s in &ddl {
        let rerunnable = s.contains("IF NOT EXISTS")
            || s.starts_with("CREATE OR REPLACE")
            || s.starts_with("CREATE VIEW") // after the DO block drops every view
            || s.starts_with("COMMENT ON STATISTICS") // idempotent overwrite of tag
            || s.starts_with("DO ")
            || s.starts_with("REVOKE")
            || s.starts_with("GRANT");
        assert!(rerunnable, "{s}");
        assert!(
            !s.contains(';') || s.starts_with("DO "),
            "one statement an element: {s}"
        );
    }
    for (pg, reader) in [("Bad", "r"), ("s", "bad-role"), ("", "r"), ("s", "")] {
        assert_eq!(
            install_ddl(&schema, "scratch", pg, Some(reader))
                .unwrap_err()
                .code,
            "store_failure"
        );
    }
    let long = format!("idx_ont_{}_{}", "t".repeat(60), "p".repeat(60));
    let short = pg_ident(&long);
    assert!(short.len() <= MAX_IDENT_BYTES);
    assert!(short.starts_with(&long[..46]));
    assert_ne!(short, pg_ident(&format!("{long}x")));
    assert_eq!(pg_ident("object_desk_task"), "object_desk_task");
}

// spec: specs/ont/store-pg.md#R10
#[test]
fn creates_the_tables_and_the_time_functions() {
    let ddl = install_ddl(&desk(), "scratch", "ont_desk", Some("ont_reader")).unwrap();
    assert_eq!(ddl[0], "CREATE SCHEMA IF NOT EXISTS \"ont_desk\"");
    for table in [
        "schema_installs",
        "history",
        "heads",
        "action_log",
        "action_edits",
        "fn_calls",
    ] {
        find(
            &ddl,
            &format!("CREATE TABLE IF NOT EXISTS \"ont_desk\".{table} ("),
        );
    }
    let heads = find(&ddl, "CREATE TABLE IF NOT EXISTS \"ont_desk\".heads (");
    for column in [
        "type TEXT COLLATE \"C\" NOT NULL",
        "key TEXT COLLATE \"C\" NOT NULL",
        "fields JSONB NOT NULL",
        "revision TEXT COLLATE \"C\" NOT NULL",
        "sequence BIGINT NOT NULL REFERENCES \"ont_desk\".history(sequence)",
        "scope TEXT NOT NULL",
        "retracted BOOLEAN NOT NULL",
        "PRIMARY KEY (type, key)",
        "UNIQUE (type, sequence)",
        ") PARTITION BY LIST (type)",
    ] {
        assert!(heads.contains(column), "{column}");
    }
    let guard = find(&ddl, "DO $ont$ BEGIN");
    assert!(guard.contains("c.relkind <> 'p'") && guard.contains("ERRCODE = '42809'"));
    find(
        &ddl,
        "CREATE TABLE IF NOT EXISTS \"ont_desk\".heads_default PARTITION OF \"ont_desk\".heads DEFAULT",
    );
    find(
        &ddl,
        "CREATE TABLE IF NOT EXISTS \"ont_desk\".\"heads_t_desk_task\" PARTITION OF \"ont_desk\".heads FOR VALUES IN ('desk_task')",
    );
    find(
        &ddl,
        "CREATE TABLE IF NOT EXISTS \"ont_desk\".\"heads_t_desk_person\" PARTITION OF \"ont_desk\".heads FOR VALUES IN ('desk_person')",
    );
    assert!(
        find(&ddl, "CREATE TABLE IF NOT EXISTS \"ont_desk\".history")
            .contains("fields JSONB NOT NULL")
    );
    find(
        &ddl,
        "CREATE INDEX IF NOT EXISTS fn_calls_by_call ON \"ont_desk\".fn_calls(function, parameters_sha256, seq)",
    );
    let day = find(
        &ddl,
        "CREATE OR REPLACE FUNCTION \"ont_desk\".ont_day(t bigint) RETURNS text",
    );
    assert!(
        day.contains("IMMUTABLE STRICT")
            && day.contains("253402300799")
            && day.contains("'YYYY-MM-DD'")
    );
    let minutes = find(
        &ddl,
        "CREATE OR REPLACE FUNCTION \"ont_desk\".ont_minutes(a bigint, b bigint) RETURNS bigint",
    );
    assert!(minutes.contains("(b - a) / 60") && minutes.contains("9223372036854775807"));
}

// spec: specs/ont/store-pg.md#R11
#[test]
fn indexes_and_statistics_per_type() {
    let ddl = install_ddl(&desk(), "scratch", "ont_desk", Some("ont_reader")).unwrap();
    assert!(ddl.contains(&"CREATE INDEX IF NOT EXISTS \"idx_ont_desk_task_status\" ON \"ont_desk\".\"heads_t_desk_task\" ((((fields #>> '{status,value}') COLLATE \"C\"))) WHERE NOT retracted".to_string()));
    assert!(ddl.contains(&"CREATE INDEX IF NOT EXISTS \"idx_ont_desk_task_due\" ON \"ont_desk\".\"heads_t_desk_task\" ((CAST((fields #>> '{due,value}') AS bigint))) WHERE NOT retracted".to_string()));
    assert!(ddl.iter().any(|s| s.contains("\"idx_ont_desk_task_owner\"")
        && s.contains("(fields #> '{owner,value}')")
        && s.contains("ON \"ont_desk\".\"heads_t_desk_task\"")
        && s.ends_with("WHERE NOT retracted")));
    assert!(
        ddl.iter()
            .any(|s| s.contains("\"idx_ont_desk_task_owner_nk\"")
                && s.contains("((fields #> '{owner,value}') #>> '{native_key}')")
                && s.contains("ON \"ont_desk\".\"heads_t_desk_task\"")
                && s.ends_with("WHERE NOT retracted"))
    );
    assert!(
        ddl.iter()
            .any(|s| s.contains("\"idx_ont_desk_task_urgent\"")
                && s.contains("ON \"ont_desk\".\"heads_t_desk_task\""))
    );
    for not_indexed in ["title", "minutes", "helpers"] {
        assert!(
            !ddl.iter()
                .any(|s| s.contains(&format!("idx_ont_desk_task_{not_indexed}")))
        );
    }
    assert!(
        !ddl.iter().any(|s| s.contains("\"stat_ont_desk_person\"")),
        "zero-index type must not emit 1-column CREATE STATISTICS"
    );
    let stat = find(
        &ddl,
        "CREATE STATISTICS IF NOT EXISTS \"ont_desk\".\"stat_ont_desk_task\" (mcv) ON retracted, (((fields #>> '{status,value}') COLLATE \"C\"))",
    );
    assert!(stat.ends_with("FROM \"ont_desk\".\"heads_t_desk_task\""));
    let (indexes, stats) = derived_names(&desk()).unwrap();
    assert_eq!(
        indexes,
        [
            "idx_ont_desk_task_due",
            "idx_ont_desk_task_owner",
            "idx_ont_desk_task_owner_nk",
            "idx_ont_desk_task_status",
            "idx_ont_desk_task_urgent"
        ]
    );
    assert_eq!(stats, ["stat_ont_desk_task"]);
    for name in indexes {
        assert!(
            ddl.iter()
                .any(|s| s.starts_with(&format!("CREATE INDEX IF NOT EXISTS \"{name}\"")))
        );
    }
    // At most 8 columns and expressions, prioritizing status/state/role/etc.
    let work = install_ddl(
        &repo_schema("work.schema.json"),
        "corpus",
        "work",
        Some("ont_reader"),
    )
    .unwrap();
    for s in work.iter().filter(|s| s.starts_with("CREATE STATISTICS")) {
        assert!(s.matches("(fields").count() <= 6, "{s}");
    }
    let unit_stat = find(
        &work,
        "CREATE STATISTICS IF NOT EXISTS \"work\".\"stat_ont_unit\"",
    );
    assert!(
        unit_stat.contains("'{state,value}'"),
        "stat_ont_unit must prioritize state over alphabetical timestamp columns: {unit_stat}"
    );
    let run_stat = find(
        &work,
        "CREATE STATISTICS IF NOT EXISTS \"work\".\"stat_ont_run\"",
    );
    assert!(
        run_stat.contains("'{status,value}'") && run_stat.contains("'{role,value}'"),
        "stat_ont_run must prioritize status and role: {run_stat}"
    );
    assert!(
        work.iter().any(|s| s.contains("a.attcompression <> 'l'")
            && s.contains(
                "ALTER TABLE \"work\".\"heads\" ALTER COLUMN fields SET COMPRESSION lz4"
            )),
        "DDL must guard lz4 compression on heads.fields with attcompression <> 'l'"
    );
    assert!(
        work.iter().any(
            |s| s.starts_with("COMMENT ON STATISTICS \"work\".\"stat_ont_unit\" IS 'ont-stat:")
        ),
        "DDL must tag stat_ont_unit with an ont-stat: expression-list digest"
    );
}

// spec: specs/ont/store-pg.md#R12
#[test]
fn owner_rights_views() {
    let ddl = install_ddl(&desk(), "scratch", "ont_desk", Some("ont_reader")).unwrap();
    assert_eq!(
        find(&ddl, "CREATE VIEW \"ont_desk\".\"object_desk_task\""),
        "CREATE VIEW \"ont_desk\".\"object_desk_task\" WITH (security_invoker = false) AS SELECT key AS _key, revision AS _revision, sequence AS _sequence, scope AS _scope, \
CAST((fields #>> '{due,value}') AS bigint) AS \"due\", (fields #> '{helpers,value}') AS \"helpers\", CAST((fields #>> '{minutes,value}') AS bigint) AS \"minutes\", \
(fields #> '{owner,value}') AS \"owner\", ((fields #>> '{status,value}') COLLATE \"C\") AS \"status\", ((fields #>> '{title,value}') COLLATE \"C\") AS \"title\", \
CAST(CAST((fields #>> '{urgent,value}') AS boolean) AS integer) AS \"urgent\" FROM \"ont_desk\".\"heads_t_desk_task\" WHERE type = 'desk_task' AND NOT retracted"
    );
    let one = find(&ddl, "CREATE VIEW \"ont_desk\".\"link_task_owner\"");
    assert!(
        one.contains(
            "FROM \"ont_desk\".\"heads_t_desk_task\" WHERE type = 'desk_task' AND NOT retracted"
        ) && one.contains("fields #>> '{owner,value,object_type}' AS _to_type")
            && one.contains("jsonb_typeof(fields #> '{owner,value}') = 'object'")
    );
    let many = find(&ddl, "CREATE VIEW \"ont_desk\".\"link_task_helpers\"");
    assert!(
        many.contains(
            "FROM \"ont_desk\".\"heads_t_desk_task\" AS h CROSS JOIN LATERAL jsonb_array_elements("
        ) && many.contains("j.value #>> '{native_key}' AS _to_key")
    );
    assert!(many.contains("WHERE h.type = 'desk_task' AND NOT h.retracted"));
    for s in ddl.iter().filter(|s| s.starts_with("CREATE VIEW")) {
        assert!(s.contains("WITH (security_invoker = false)"));
    }
}

// spec: specs/ont/store-pg.md#R13
#[test]
fn drops_stale_views_indexes_and_statistics_first() {
    let ddl = install_ddl(&desk(), "scratch", "ont_desk", Some("ont_reader")).unwrap();
    let at = |p: &str| ddl.iter().position(|s| s.starts_with(p)).unwrap();
    let cleanup_at = at("DO $ont$ DECLARE");
    let block = &ddl[cleanup_at];
    assert!(at("DO $ont$ BEGIN") < at("CREATE TABLE IF NOT EXISTS \"ont_desk\".heads_default"));
    assert!(at("CREATE TABLE IF NOT EXISTS \"ont_desk\".\"heads_t_desk_task\"") < cleanup_at);
    assert!(cleanup_at < at("CREATE INDEX IF NOT EXISTS \"idx_ont_"));
    assert!(cleanup_at < at("CREATE VIEW"));
    assert!(block.contains("c.relname LIKE 'object\\_%' OR c.relname LIKE 'link\\_%'"));
    assert!(block.contains("DROP VIEW %I.%I"));
    assert!(block.contains("c.relkind IN ('i', 'I') AND c.relname LIKE 'idx\\_ont\\_%'"));
    assert!(block.contains("c.relname <> ALL (ARRAY['idx_ont_desk_task_due',"));
    assert!(block.contains("t.relname = 'heads'"));
    assert!(block.contains("x.stxname <> ALL (ARRAY['stat_ont_desk_task']::text[])"));
    assert!(!block.contains("DROP TABLE"));
    assert!(block.ends_with("END $ont$"));
    assert_eq!(block.matches('(').count(), block.matches(')').count());
}

// spec: specs/ont/store-pg.md#R14
#[test]
fn reader_role_reads_views_only() {
    let ddl = install_ddl(&desk(), "scratch", "ont_desk", Some("ont_reader")).unwrap();
    let tail: Vec<&String> = ddl
        .iter()
        .filter(|s| s.starts_with("REVOKE") || s.starts_with("GRANT"))
        .collect();
    assert_eq!(
        tail,
        [
            "REVOKE ALL ON ALL TABLES IN SCHEMA \"ont_desk\" FROM PUBLIC",
            "REVOKE ALL ON TABLE \"ont_desk\".schema_installs, \"ont_desk\".history, \"ont_desk\".heads, \"ont_desk\".action_log, \"ont_desk\".action_edits, \"ont_desk\".fn_calls FROM PUBLIC, \"ont_reader\"",
            "REVOKE ALL ON ALL SEQUENCES IN SCHEMA \"ont_desk\" FROM PUBLIC, \"ont_reader\"",
            "REVOKE CREATE ON SCHEMA \"ont_desk\" FROM PUBLIC, \"ont_reader\"",
            "REVOKE ALL ON FUNCTION \"ont_desk\".ont_day(bigint), \"ont_desk\".ont_minutes(bigint, bigint) FROM PUBLIC",
            "GRANT USAGE ON SCHEMA \"ont_desk\" TO \"ont_reader\"",
            "GRANT EXECUTE ON FUNCTION \"ont_desk\".ont_day(bigint), \"ont_desk\".ont_minutes(bigint, bigint) TO \"ont_reader\"",
            "GRANT SELECT ON \"ont_desk\".\"object_desk_person\", \"ont_desk\".\"object_desk_task\", \"ont_desk\".\"link_task_helpers\", \"ont_desk\".\"link_task_owner\" TO \"ont_reader\"",
        ]
    );
    // The corpus and work schemas give a view a type and a link, all granted.
    for (file, pg) in [
        ("corpus.schema.json", "corpus"),
        ("work.schema.json", "work"),
    ] {
        let schema = repo_schema(file);
        let ddl = install_ddl(&schema, "corpus", pg, Some("ont_reader")).unwrap();
        let grant = ddl.last().unwrap();
        assert!(grant.starts_with("GRANT SELECT ON"));
        for t in schema.object_types.keys() {
            assert!(
                grant.contains(&format!(
                    "\"{pg}\".\"{}\"",
                    pg_ident(&format!("object_{t}"))
                )),
                "{t}"
            );
        }
        for l in schema.link_types.keys() {
            assert!(
                grant.contains(&format!("\"{}\"", pg_ident(&format!("link_{l}")))),
                "{l}"
            );
        }
        assert!(!grant.contains(".heads") && !grant.contains(".history"));
    }
}

// spec: specs/ont/store-pg.md#R14
#[test]
fn install_ddl_without_reader_grants_nothing() {
    for (schema, pg) in [
        (desk(), "ont_desk"),
        (repo_schema("corpus.schema.json"), "corpus"),
        (repo_schema("work.schema.json"), "work"),
    ] {
        let db = if schema.domain == "desk" {
            "scratch"
        } else {
            "corpus"
        };
        let none = install_ddl(&schema, db, pg, None).unwrap();
        assert!(!none.iter().any(|s| s.starts_with("GRANT")), "{none:?}");
        assert!(!none.iter().any(|s| s.contains("ont_reader")), "{none:?}");
        let s = format!("\"{pg}\"");
        let tail: Vec<String> = none
            .iter()
            .filter(|t| t.starts_with("REVOKE"))
            .cloned()
            .collect();
        let functions = format!("{s}.ont_day(bigint), {s}.ont_minutes(bigint, bigint)");
        assert_eq!(
            tail,
            [
                format!("REVOKE ALL ON ALL TABLES IN SCHEMA {s} FROM PUBLIC"),
                format!(
                    "REVOKE ALL ON TABLE {s}.schema_installs, {s}.history, {s}.heads, {s}.action_log, {s}.action_edits, {s}.fn_calls FROM PUBLIC"
                ),
                format!("REVOKE ALL ON ALL SEQUENCES IN SCHEMA {s} FROM PUBLIC"),
                format!("REVOKE CREATE ON SCHEMA {s} FROM PUBLIC"),
                format!("REVOKE ALL ON FUNCTION {functions} FROM PUBLIC"),
            ]
        );
        assert_eq!(none.last(), tail.last());

        // With a reader the statements are the same ones as before, plus
        // the three revokes also name the reader, the partition revoke DO
        // block, then the usage, execute and view grants follow.
        let some = install_ddl(&schema, db, pg, Some("ont_reader")).unwrap();
        let reader = "\"ont_reader\"";
        let mut expected: Vec<String> = none
            .iter()
            .map(|t| {
                let named = t.starts_with("REVOKE ALL ON TABLE ")
                    || t.starts_with("REVOKE ALL ON ALL SEQUENCES ")
                    || t.starts_with("REVOKE CREATE ON SCHEMA ");
                if named {
                    format!("{t}, {reader}")
                } else {
                    t.clone()
                }
            })
            .collect();
        let revoke_parts = some
            .iter()
            .find(|s| s.contains("REVOKE ALL ON TABLE %I.%I FROM %I"))
            .unwrap();
        assert!(revoke_parts.contains("c.relispartition"));
        assert!(revoke_parts.contains("'ont_reader'"));
        expected.push(revoke_parts.clone());
        expected.push(format!("GRANT USAGE ON SCHEMA {s} TO {reader}"));
        expected.push(format!("GRANT EXECUTE ON FUNCTION {functions} TO {reader}"));
        let grant = some.last().unwrap();
        assert!(grant.starts_with("GRANT SELECT ON ") && grant.ends_with(&format!(" TO {reader}")));
        expected.push(grant.clone());
        assert_eq!(some, expected);
    }
    assert_eq!(
        install_ddl(&desk(), "scratch", "ont_desk", Some("bad-role"))
            .unwrap_err()
            .code,
        "store_failure"
    );
}

/// The DDL of `schema` without the block that drops empty partitions, with
/// every `CREATE STATISTICS` statement and the other `DO` blocks masked, one
/// statement a line, as SHA-256 hex.
fn masked_sha256(schema: &Schema, pg: &str, reader: Option<&str>) -> String {
    use sha2::{Digest, Sha256};
    let ddl = install_ddl(schema, "scratch", pg, reader).unwrap();
    let masked: Vec<&str> = ddl
        .iter()
        .filter(|s| !s.contains("DROP TABLE"))
        .map(|s| {
            if s.starts_with("CREATE STATISTICS ") {
                "<stat>"
            } else if s.starts_with("DO $ont$") {
                "<do>"
            } else {
                s.as_str()
            }
        })
        .collect();
    let digest = Sha256::digest(masked.join("\n").as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

// spec: specs/ont/store-pg.md#R11
#[test]
fn statements_other_than_statistics_and_cleanup_are_unchanged() {
    // Pinned on the R11/R12 DDL (LIST-partitioned heads, guarded lz4 fields DO
    // blocks, per-partition indexes including Ref `_nk`, stat comment tag,
    // Option B views over heads_t_<type> with `type = '<type>' AND NOT retracted`,
    // and partition revoke DO block).
    let with_reader = masked_sha256(&desk(), "ont_desk", Some("ont_reader"));
    let without = masked_sha256(&desk(), "ont_desk", None);
    assert_eq!(
        (with_reader.as_str(), without.as_str()),
        (
            "2d28adf54a4feee1342e76a900c899902de3993d55dd44d9d366161dcbc8b168",
            "daa6bc46973633352a6fc8652064774057b621e893ee1b1f13ec631cbf682e64"
        )
    );
}

// spec: specs/ont/store-pg.md#R11
#[test]
fn statistics_objects_are_mcv_only() {
    for (schema, pg) in [
        (desk(), "ont_desk"),
        (repo_schema("corpus.schema.json"), "corpus"),
        (repo_schema("work.schema.json"), "work"),
    ] {
        let db = if schema.domain == "desk" {
            "scratch"
        } else {
            "corpus"
        };
        let ddl = install_ddl(&schema, db, pg, Some("ont_reader")).unwrap();
        let stats: Vec<&String> = ddl
            .iter()
            .filter(|s| {
                s.contains("STATISTICS")
                    && !s.starts_with("DO ")
                    && !s.starts_with("COMMENT ON STATISTICS")
            })
            .collect();
        let (_, names) = derived_names(&schema).unwrap();
        assert_eq!(stats.len(), names.len());
        for (s, name) in stats.iter().zip(&names) {
            let head = format!(
                "CREATE STATISTICS IF NOT EXISTS \"{pg}\".\"{name}\" (mcv) ON retracted, ("
            );
            assert!(s.starts_with(&head), "{s}");
            assert!(s.contains(&format!(" FROM \"{pg}\".\"heads_t_")), "{s}");
            for other in ["ndistinct", "dependencies"] {
                assert!(!s.contains(other), "{s}");
            }
        }
    }
    // work.schema.json has installed_artifact with 0 indexed properties.
    let work_schema = repo_schema("work.schema.json");
    let (_, work_stats) = derived_names(&work_schema).unwrap();
    assert!(
        !work_stats
            .iter()
            .any(|n| n == "stat_ont_installed_artifact"),
        "zero-index type must not appear in derived_names"
    );
}

// spec: specs/ont/store-pg.md#R13
#[test]
fn cleanup_drops_statistics_of_other_kinds() {
    let ddl = install_ddl(&desk(), "scratch", "ont_desk", Some("ont_reader")).unwrap();
    let at = |p: &str| ddl.iter().position(|s| s.starts_with(p)).unwrap();
    let cleanup_at = at("DO $ont$ DECLARE");
    let block = &ddl[cleanup_at];
    assert!(cleanup_at < at("CREATE STATISTICS"));
    assert!(block.contains(
        "AND (x.stxname <> ALL (ARRAY['stat_ont_desk_task']::text[]) \
OR 'd' = ANY (x.stxkind) OR 'f' = ANY (x.stxkind) \
OR EXISTS (SELECT 1 FROM pg_catalog.pg_class t WHERE t.oid = x.stxrelid AND t.relname = 'heads') \
OR NOT EXISTS (SELECT 1 FROM unnest(ARRAY['stat_ont_desk_task']::text[], ARRAY["
    ));
    assert!(block.contains("pg_catalog.obj_description(x.oid, 'pg_statistic_ext')"));
    assert!(block.contains("EXECUTE format('DROP STATISTICS %I.%I', 'ont_desk', r.stxname)"));
    assert!(!block.contains("indkey") && block.matches("stxkind").count() == 2);
    assert_eq!(block.matches('(').count(), block.matches(')').count());
}

// spec: specs/ont/store-pg.md#R10
// spec: specs/ont/store-pg.md#R13
#[test]
fn default_type_name_does_not_collide_with_default_partition() {
    let v = json!({"format":"ontology-schema/v1","domain":"desk","version":1,
        "namespace":{"instance":"test","account":"root"},
        "object_types":{
            "default":{"owner":"ontology","primary_key":{"from":"$action_id"},
                "properties":{"name":{"type":"string","required":true}}}}});
    let schema = Schema::parse(v.to_string().as_bytes()).unwrap();
    let ddl = install_ddl(&schema, "scratch", "ont_desk", None).unwrap();
    find(
        &ddl,
        "CREATE TABLE IF NOT EXISTS \"ont_desk\".heads_default PARTITION OF \"ont_desk\".heads DEFAULT",
    );
    find(
        &ddl,
        "CREATE TABLE IF NOT EXISTS \"ont_desk\".\"heads_t_default\" PARTITION OF \"ont_desk\".heads FOR VALUES IN ('default')",
    );
    let view = find(&ddl, "CREATE VIEW \"ont_desk\".\"object_default\"");
    assert!(view.contains(
        "FROM \"ont_desk\".\"heads_t_default\" WHERE type = 'default' AND NOT retracted"
    ));
    // The cleanup of views and indexes drops no table; the block after it drops
    // the partitions of removed types, and only the empty ones.
    let v2 = json!({"format":"ontology-schema/v1","domain":"desk","version":2,
        "namespace":{"instance":"test","account":"root"},
        "object_types":{
            "other":{"owner":"ontology","primary_key":{"from":"$action_id"},
                "properties":{"name":{"type":"string","required":true}}}}});
    let ddl2 = install_ddl(
        &Schema::parse(v2.to_string().as_bytes()).unwrap(),
        "scratch",
        "ont_desk",
        None,
    )
    .unwrap();
    let cleanup = find(&ddl2, "DO $ont$ DECLARE");
    assert!(!cleanup.contains("DROP TABLE"));
    assert!(!cleanup.contains("heads_t_default") && !cleanup.contains("heads_default"));
    let at = ddl2.iter().position(|s| s == cleanup).unwrap();
    let partitions = &ddl2[at + 1];
    assert!(partitions.contains("c.relname <> ALL (ARRAY['heads_t_other']::text[])"));
    assert!(partitions.contains("IF NOT held THEN EXECUTE format('DROP TABLE %I.%I'"));
    assert!(!partitions.contains("heads_default") && !partitions.contains("CASCADE"));
}

#[test]
fn wave18_schema_sql_excludes_action_log_online_index() {
    // M-3: action_log_by_outcome_seq MUST NOT be in ont-pg/schema.sql (ddl::TABLES),
    // and TABLES must take zero ALTER TABLE / CREATE INDEX locks on action_log.
    let tables = ont_pg::ddl::TABLES;
    assert!(
        !tables.contains("action_log_by_outcome_seq"),
        "action_log_by_outcome_seq must be managed strictly by online CONCURRENTLY reconciler"
    );
    for stmt in tables.split(';') {
        let up = stmt.to_ascii_uppercase();
        if up.contains("ACTION_LOG") {
            assert!(
                !up.contains("ALTER TABLE"),
                "unexpected ALTER TABLE touching action_log: {stmt}"
            );
            assert!(
                !up.contains("CREATE INDEX"),
                "unexpected CREATE INDEX touching action_log: {stmt}"
            );
        }
    }
}
