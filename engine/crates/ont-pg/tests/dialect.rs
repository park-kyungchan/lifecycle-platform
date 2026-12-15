//! The rewrite of functions of kind sql to PostgreSQL (`specs/ont/store-pg.md`
//! R15 to R20), on a synthetic schema and on every function of kind sql of
//! the corpus and work schemas.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use ont_core::schema::{FunctionKind, MAX_SQL_BYTES, Schema};
use ont_pg::{TranslatedSql, translate_select, translate_select_views};
use ont_sql::SelectRefusal;
use serde_json::json;
use std::path::Path;

fn desk() -> Schema {
    let v = json!({"format":"ontology-schema/v1","domain":"desk","version":1,
        "namespace":{"instance":"test","account":"root"},
        "object_types":{"desk_task":{"owner":"ontology","primary_key":{"from":"$action_id"},
            "properties":{"title":{"type":"string","required":true},
                "tags":{"type":{"array":"string"},"required":false},
                "due":{"type":"timestamp","required":true}}}},
        "link_types":{}});
    Schema::parse(v.to_string().as_bytes()).unwrap()
}

fn tr(sql: &str, order: &[&str]) -> Result<TranslatedSql, SelectRefusal> {
    let order: Vec<String> = order.iter().map(|s| s.to_string()).collect();
    translate_select(&desk(), "ont_desk", sql, &order)
}
fn ok(sql: &str) -> String {
    tr(sql, &["a", "b"]).unwrap().sql
}
fn prepare_err(sql: &str) -> String {
    match tr(sql, &["a", "b"]) {
        Err(SelectRefusal::Prepare(m)) => m,
        other => panic!("{sql}: {other:?}"),
    }
}
const T: &str = "\"ont_desk\".\"object_desk_task\"";

// spec: specs/ont/store-pg.md#R15
#[test]
fn refuses_what_is_not_one_select_over_views() {
    let denied = |sql: &str| match tr(sql, &[]) {
        Err(SelectRefusal::Denied { action, name }) => (action, name.unwrap_or_default()),
        other => panic!("{sql}: {other:?}"),
    };
    assert_eq!(
        denied("DELETE FROM object_desk_task"),
        ("statement", "delete".into())
    );
    assert_eq!(
        denied("WITH x AS (SELECT 1) SELECT * FROM x"),
        ("statement", "with".into())
    );
    assert_eq!(denied("SELECT * FROM heads"), ("read", "heads".into()));
    assert_eq!(
        denied("SELECT * FROM object_desk_task AS t JOIN history AS h ON 1"),
        ("read", "history".into())
    );
    assert_eq!(
        denied("SELECT * FROM object_desk_task, schema_installs"),
        ("read", "schema_installs".into())
    );
    assert_eq!(
        denied("SELECT (SELECT count(*) FROM action_log)"),
        ("read", "action_log".into())
    );
    assert_eq!(
        denied("SELECT * FROM main.object_desk_task"),
        ("read", "main".into())
    );
    assert_eq!(
        denied("SELECT * FROM json_tree('[]')"),
        ("function", "json_tree".into())
    );
    assert_eq!(
        denied("SELECT pg_read_file('x')"),
        ("function", "pg_read_file".into())
    );
    assert_eq!(
        denied("SELECT pg_catalog.pg_sleep(1)"),
        ("function", "pg_sleep".into())
    );
    assert!(prepare_err("SELECT 1; SELECT 2").contains("more than one statement"));
    assert!(prepare_err("SELECT 1; DROP TABLE heads").contains("more than one statement"));
    assert!(prepare_err("SELECT ?1").contains("not supported"));
    assert!(prepare_err("SELECT @a").contains("not supported"));
    assert!(prepare_err("SELECT $a").contains("not supported"));
    assert!(prepare_err("SELECT 1::text").contains("not supported"));
    assert!(prepare_err("SELECT title->>'$.a' FROM object_desk_task").contains("->"));
    assert!(prepare_err("SELECT title GLOB 'a*' FROM object_desk_task").contains("glob"));
    assert!(prepare_err("SELECT typeof(title) FROM object_desk_task").contains("typeof"));
    assert!(prepare_err("SELECT X'00'").contains("prefix"));
    assert!(prepare_err("SELECT 'a").contains("unterminated"));
    assert!(prepare_err("SELECT (1").contains("unbalanced"));
    assert!(prepare_err("").contains("empty"));
    assert!(translate_select(&desk(), "Bad", "SELECT 1", &[]).is_err());
    assert_eq!(ok("SELECT 1;  "), "SELECT 1");
}

// spec: specs/ont/store-pg.md#R15
// spec: specs/ont/store-pg.md#R17
#[test]
fn refuses_quoted_calls_parenthesized_from_table_and_into() {
    let denied = |sql: &str| match tr(sql, &[]) {
        Err(SelectRefusal::Denied { action, name }) => (action, name.unwrap_or_default()),
        other => panic!("{sql}: {other:?}"),
    };
    // Quoted and schema-qualified function calls.
    assert_eq!(
        denied(r#"SELECT "pg_read_file"('x')"#),
        ("function", "pg_read_file".into())
    );
    assert_eq!(
        denied(r#"SELECT "pg_sleep"(1)"#),
        ("function", "pg_sleep".into())
    );
    assert_eq!(
        denied("SELECT `pg_sleep`(1)"),
        ("function", "pg_sleep".into())
    );
    assert_eq!(
        denied("SELECT [pg_sleep](1)"),
        ("function", "pg_sleep".into())
    );
    assert_eq!(
        denied(r#"SELECT pg_catalog."pg_read_file"('x')"#),
        ("function", "pg_read_file".into())
    );
    assert_eq!(
        denied("SELECT other_schema.lower('x')"),
        ("function", "lower".into())
    );
    assert_eq!(
        denied(r#"SELECT "other_schema".lower('x')"#),
        ("function", "lower".into())
    );
    assert_eq!(
        denied(r#"SELECT "lower"('x')"#),
        ("function", "lower".into())
    );
    assert_eq!(
        denied("SELECT other_schema.cast(1 AS text)"),
        ("function", "cast".into())
    );
    assert_eq!(
        denied(r#"SELECT * FROM "json_each"(tags)"#),
        ("function", "json_each".into())
    );
    // Parenthesized FROM table expressions and TABLE shorthand.
    assert_eq!(
        denied("SELECT * FROM (ont_desk.heads AS a JOIN ont_desk.heads AS b ON TRUE)"),
        ("read", "ont_desk".into())
    );
    assert_eq!(
        denied(
            "SELECT * FROM (pg_catalog.pg_class AS a JOIN pg_catalog.pg_namespace AS b ON TRUE)"
        ),
        ("read", "pg_catalog".into())
    );
    assert_eq!(denied("SELECT * FROM (heads)"), ("read", "heads".into()));
    assert_eq!(
        denied("SELECT * FROM ((ont_desk.heads AS a JOIN ont_desk.heads AS b ON TRUE))"),
        ("read", "ont_desk".into())
    );
    assert_eq!(
        denied("SELECT * FROM (object_desk_task AS a JOIN ont_desk.heads AS b ON TRUE)"),
        ("read", "ont_desk".into())
    );
    assert_eq!(
        denied(
            "SELECT * FROM (SELECT _key FROM object_desk_task) AS a JOIN (ont_desk.heads AS b JOIN ont_desk.heads AS c ON TRUE) ON TRUE"
        ),
        ("read", "ont_desk".into())
    );
    assert_eq!(
        denied("SELECT * FROM (TABLE ont_desk.heads) AS t"),
        ("statement", "table".into())
    );
    assert_eq!(
        denied("SELECT _key FROM object_desk_task UNION ALL TABLE ont_desk.heads"),
        ("statement", "table".into())
    );
    assert_eq!(
        denied("SELECT 1 WHERE EXISTS (TABLE ont_desk.heads)"),
        ("statement", "table".into())
    );
    assert_eq!(
        ok("SELECT * FROM (object_desk_task AS a JOIN object_desk_task AS b ON a._key = b._key)"),
        format!("SELECT * FROM ({T} AS a JOIN {T} AS b ON a._key = b._key)")
    );
    assert_eq!(
        ok(
            "SELECT * FROM ((object_desk_task AS a JOIN object_desk_task AS b ON a._key = b._key) LEFT JOIN object_desk_task AS c ON c._key = a._key)"
        ),
        format!(
            "SELECT * FROM (({T} AS a JOIN {T} AS b ON a._key = b._key) LEFT JOIN {T} AS c ON c._key = a._key)"
        )
    );
    // SELECT ... INTO, nested WITH, and locking FOR clauses.
    assert_eq!(
        denied("SELECT _key INTO TEMP leaked FROM object_desk_task"),
        ("statement", "into".into())
    );
    assert_eq!(
        denied("SELECT _key INTO leaked FROM object_desk_task"),
        ("statement", "into".into())
    );
    assert_eq!(
        denied("SELECT _key FROM object_desk_task INTO TEMP leaked"),
        ("statement", "into".into())
    );
    assert_eq!(
        denied("SELECT (WITH x AS (SELECT 1) SELECT * FROM x)"),
        ("statement", "with".into())
    );
    assert_eq!(
        denied(
            "SELECT * FROM (WITH x AS (DELETE FROM object_desk_task RETURNING 1) SELECT * FROM x) AS t"
        ),
        ("statement", "with".into())
    );
    assert_eq!(
        denied("SELECT _key FROM object_desk_task FOR UPDATE"),
        ("statement", "for".into())
    );
    assert_eq!(
        denied("SELECT _key FROM object_desk_task AS t FOR SHARE"),
        ("statement", "for".into())
    );
    assert_eq!(
        ok(r#"SELECT "into", "with", "table", "for" FROM object_desk_task"#),
        format!(r#"SELECT "into", "with", "table", "for" FROM {T}"#)
    );
    for niladic in [
        "current_timestamp",
        "CURRENT_DATE",
        "current_time",
        "current_user",
        "current_role",
        "current_catalog",
        "current_schema",
        "session_user",
        "localtime",
        "localtimestamp",
        "user",
        "SYSTEM_USER",
    ] {
        assert_eq!(
            denied(&format!("SELECT {niladic}")),
            ("function", niladic.to_ascii_lowercase())
        );
    }
    assert_eq!(
        ok(r#"SELECT "current_timestamp", t.current_timestamp FROM object_desk_task AS t"#),
        format!(r#"SELECT "current_timestamp", t.current_timestamp FROM {T} AS t"#)
    );
    assert_eq!(
        ok(r#"SELECT "user", t.user, 'user' FROM object_desk_task AS t"#),
        format!(r#"SELECT "user", t.user, 'user' FROM {T} AS t"#)
    );
    assert!(prepare_err("SELECT * FROM ()").contains("table"));
}

// spec: specs/ont/store-pg.md#R15
// spec: specs/ont/store-pg.md#R19
#[test]
fn checks_from_after_distinct_alias_and_bounds_length_and_depth() {
    let denied = |sql: &str| match tr(sql, &[]) {
        Err(SelectRefusal::Denied { action, name }) => (action, name.unwrap_or_default()),
        other => panic!("{sql}: {other:?}"),
    };
    // Column aliases named distinct (or is) must not bypass FROM checking.
    assert_eq!(
        denied("SELECT key AS distinct FROM heads"),
        ("read", "heads".into())
    );
    assert_eq!(
        denied("SELECT usename, passwd AS distinct FROM pg_catalog.pg_shadow"),
        ("read", "pg_catalog".into())
    );
    assert_eq!(
        denied("SELECT 1 AS distinct FROM object_desk_task, heads"),
        ("read", "heads".into())
    );
    assert_eq!(
        denied("SELECT a AS is DISTINCT FROM heads"),
        ("read", "heads".into())
    );
    assert_eq!(
        denied("SELECT t.is DISTINCT FROM heads"),
        ("read", "heads".into())
    );
    assert_eq!(
        denied("SELECT a IS DISTINCT FROM b FROM heads"),
        ("read", "heads".into())
    );
    assert_eq!(
        denied("SELECT a IS NOT DISTINCT FROM b FROM heads"),
        ("read", "heads".into())
    );
    assert_eq!(
        denied("SELECT 1 FROM (SELECT 1 AS distinct FROM heads) AS s"),
        ("read", "heads".into())
    );
    assert_eq!(
        denied(
            "SELECT 1 FROM object_desk_task AS a JOIN object_desk_task AS b ON a.title IS NOT DISTINCT FROM b.title JOIN heads AS h ON TRUE"
        ),
        ("read", "heads".into())
    );
    assert_eq!(
        ok("SELECT 1 AS distinct FROM object_desk_task"),
        format!("SELECT 1 AS distinct FROM {T}")
    );
    assert_eq!(
        ok("SELECT a IS DISTINCT FROM b, a IS NOT DISTINCT FROM b FROM object_desk_task"),
        format!("SELECT a IS DISTINCT FROM b, a IS NOT DISTINCT FROM b FROM {T}")
    );
    assert_eq!(
        ok("SELECT a AS is, 1 FROM object_desk_task"),
        format!("SELECT a AS is, 1 FROM {T}")
    );

    // Text size bound (MAX_SQL_BYTES) and parenthesis depth bound (64).
    let at_limit = format!("SELECT 1{}", " ".repeat(MAX_SQL_BYTES - "SELECT 1".len()));
    assert_eq!(at_limit.len(), MAX_SQL_BYTES);
    assert_eq!(ok(&at_limit), "SELECT 1");
    let over_limit = format!(
        "SELECT 1{}",
        " ".repeat(MAX_SQL_BYTES + 1 - "SELECT 1".len())
    );
    assert!(prepare_err(&over_limit).contains("exceeds"));

    let nested = |depth: usize| {
        format!(
            "SELECT {}1{} FROM object_desk_task",
            "(".repeat(depth),
            ")".repeat(depth)
        )
    };
    assert_eq!(
        ok(&nested(64)),
        format!("SELECT {}1{} FROM {T}", "(".repeat(64), ")".repeat(64))
    );
    assert!(prepare_err(&nested(65)).contains("parenthesis depth"));
    for deep in [1000, 2000, 4000] {
        assert!(prepare_err(&nested(deep)).contains("parenthesis depth"));
    }
    let nested_iif = |depth: usize| {
        format!(
            "SELECT {}1{} FROM object_desk_task",
            "iif(1, ".repeat(depth),
            ", 0)".repeat(depth)
        )
    };
    assert!(tr(&nested_iif(64), &[]).is_ok());
    assert!(prepare_err(&nested_iif(65)).contains("parenthesis depth"));
    let nested_from = |depth: usize| {
        format!(
            "SELECT * FROM {}object_desk_task{}",
            "(".repeat(depth),
            ")".repeat(depth)
        )
    };
    assert!(tr(&nested_from(64), &[]).is_ok());
    assert!(prepare_err(&nested_from(65)).contains("parenthesis depth"));
}

// spec: specs/ont/store-pg.md#R16
#[test]
fn numbers_parameters_in_declared_order() {
    let t = tr(
        "SELECT :b, :now, :a, :b FROM object_desk_task WHERE due < :now",
        &["a", "b", "c"],
    )
    .unwrap();
    assert_eq!(
        t.sql,
        format!("SELECT $2, $3, $1, $2 FROM {T} WHERE due < $3")
    );
    assert_eq!(t.params, ["a", "b", "now"]);
    let t = tr("SELECT :c", &["a", "b", "c"]).unwrap();
    assert_eq!(
        (t.sql.as_str(), t.params.as_slice()),
        ("SELECT $1", &["c".to_string()][..])
    );
    let t = tr("SELECT :now, :a", &["now", "a"]).unwrap();
    assert_eq!(t.sql, "SELECT $1, $2");
    assert!(prepare_err("SELECT :zzz").contains("parameter :zzz is not declared"));
    assert_eq!(
        ok("SELECT ont_day(due), ont_minutes(due, :now) FROM object_desk_task"),
        format!("SELECT \"ont_desk\".ont_day(due), \"ont_desk\".ont_minutes(due, $1) FROM {T}")
    );
}

// spec: specs/ont/store-pg.md#R17
#[test]
fn rewrites_json_each_and_joins() {
    let each = |x: &str| {
        format!(
            "jsonb_array_elements_text(CASE WHEN jsonb_typeof({x}) = 'array' THEN {x} ELSE CAST('[]' AS jsonb) END)"
        )
    };
    assert_eq!(
        ok(
            "SELECT t._key, j.value FROM object_desk_task AS t LEFT JOIN json_each(coalesce(t.tags, '[]')) AS j WHERE j.value LIKE 'a%'"
        ),
        format!(
            "SELECT t._key, j.value FROM {T} AS t LEFT JOIN {} AS j(value) ON TRUE WHERE j.value ILIKE 'a%'",
            each("CAST(coalesce(t.tags, '[]') AS jsonb)")
        )
    );
    assert_eq!(
        ok("SELECT value FROM object_desk_task, json_each(tags)"),
        format!(
            "SELECT value FROM {T}, {} AS json_each(value)",
            each("CAST(tags AS jsonb)")
        )
    );
    assert_eq!(
        ok(
            "SELECT x.value FROM object_desk_task t JOIN json_each(t.tags, '$.a[0]') x JOIN object_desk_task u ON u._key = x.value"
        ),
        format!(
            "SELECT x.value FROM {T} AS t JOIN {} AS x(value) ON TRUE JOIN {T} AS u ON u._key = x.value",
            each("(CAST(t.tags AS jsonb) #> '{a,0}')")
        )
    );
    assert_eq!(
        ok("SELECT 1 FROM object_desk_task AS a CROSS JOIN object_desk_task AS b"),
        format!("SELECT 1 FROM {T} AS a CROSS JOIN {T} AS b")
    );
    assert_eq!(
        ok(
            "SELECT 1 FROM (SELECT _key FROM object_desk_task) AS s JOIN object_desk_task AS t USING (_key)"
        ),
        format!("SELECT 1 FROM (SELECT _key FROM {T}) AS s JOIN {T} AS t USING (_key)")
    );
}

// spec: specs/ont/store-pg.md#R18
#[test]
fn rewrites_functions_nested() {
    let cases = [
        (
            "SELECT json_extract(:a, '$.native_key')",
            "SELECT (CAST($1 AS jsonb) #>> '{native_key}')",
        ),
        (
            "SELECT json_extract(x, '$')",
            "SELECT (CAST(x AS jsonb) #>> '{}')",
        ),
        (
            "SELECT iif(a = 1, 'y', 'n')",
            "SELECT CASE WHEN a = 1 THEN 'y' ELSE 'n' END",
        ),
        ("SELECT IIF(a, b)", "SELECT CASE WHEN a THEN b END"),
        (
            "SELECT iif(a, iif(b, 1, 2), ifnull(c, 3))",
            "SELECT CASE WHEN a THEN CASE WHEN b THEN 1 ELSE 2 END ELSE coalesce(c, 3) END",
        ),
        (
            "SELECT printf('%.6f', x / 1000000.0)",
            "SELECT concat(round(CAST(coalesce(x / 1000000.0, 0) AS numeric), 6))",
        ),
        (
            "SELECT printf('%s/%d = 100%%', a, b)",
            "SELECT concat(CAST(a AS text), '/', CAST(trunc(CAST(coalesce(b, 0) AS numeric)) AS bigint), ' = 100%')",
        ),
        (
            "SELECT format('n:%f', a)",
            "SELECT concat('n:', round(CAST(coalesce(a, 0) AS numeric), 6))",
        ),
        (
            "SELECT substr(title, 1, 10), substring(due, 3)",
            "SELECT substr(CAST(title AS text), 1, 10), substr(CAST(due AS text), 3)",
        ),
        (
            "SELECT length(x) - 2, instr(a, 'b')",
            "SELECT length(CAST(x AS text)) - 2, strpos(CAST(a AS text), CAST('b' AS text))",
        ),
        (
            "SELECT char(72, 105), unicode('H')",
            "SELECT concat(chr(72), chr(105)), ascii('H')",
        ),
        ("SELECT like('a%', x)", "SELECT (x ILIKE 'a%')"),
        (
            "SELECT max(a, b), min(a, b, c), max(a), count(*), count(DISTINCT a)",
            "SELECT greatest(a, b), least(a, b, c), max(a), count(*), count(DISTINCT a)",
        ),
        (
            "SELECT total(a), group_concat(a), group_concat(DISTINCT a, ';')",
            "SELECT CAST(coalesce(sum(a), 0) AS double precision), string_agg(CAST(a AS text), ','), string_agg(DISTINCT CAST(a AS text), ';')",
        ),
        (
            "SELECT round(a, 2), round(a), ABS(a), Lower(a)",
            "SELECT round(CAST(a AS numeric), 2), round(a), abs(a), lower(a)",
        ),
        (
            "SELECT coalesce((SELECT json_extract(t.tags, '$[1]') FROM object_desk_task AS t LIMIT 1), '')",
            "SELECT coalesce((SELECT (CAST(t.tags AS jsonb) #>> '{1}') FROM \"ont_desk\".\"object_desk_task\" AS t LIMIT 1), '')",
        ),
    ];
    for (sqlite, pg) in cases {
        assert_eq!(ok(sqlite), pg, "{sqlite}");
    }
    assert!(prepare_err("SELECT json_extract(x, '$.a', '$.b')").contains("json_extract"));
    assert!(prepare_err("SELECT json_extract(x, :a)").contains("JSON path"));
    assert!(prepare_err("SELECT json_extract(x, '$.a b')").contains("JSON path"));
    assert!(prepare_err("SELECT printf('%5d', 1)").contains("%5d"));
    assert!(prepare_err("SELECT printf('%s %s', 1)").contains("fewer arguments"));
    assert!(prepare_err("SELECT printf(:a, 1)").contains("literal format"));
}

// spec: specs/ont/store-pg.md#R19
#[test]
fn rewrites_operators_and_casts() {
    let cases = [
        (
            "SELECT a == b, a != b, a <> b, a || b",
            "SELECT a = b, a != b, a <> b, a || b",
        ),
        (
            "SELECT a NOT LIKE 'x%' AND b like 'y'",
            "SELECT a NOT ILIKE 'x%' AND b ILIKE 'y'",
        ),
        (
            "SELECT a NOT LIKE ('x' || '%') AND NOT like('y%', b)",
            "SELECT a NOT ILIKE ('x' || '%') AND NOT (b ILIKE 'y%')",
        ),
        (
            "SELECT a IS b, a IS NOT b, a IS NULL, a IS NOT NULL, a IS NOT DISTINCT FROM b",
            "SELECT a IS NOT DISTINCT FROM b, a IS DISTINCT FROM b, a IS NULL, a IS NOT NULL, a IS NOT DISTINCT FROM b",
        ),
        (
            "SELECT CAST(a AS INTEGER), cast(b as real), CAST(c AS TEXT), CAST(json_extract(x, '$.n') AS NUMERIC)",
            "SELECT CAST(a AS bigint), CAST(b AS double precision), CAST(c AS text), CAST((CAST(x AS jsonb) #>> '{n}') AS numeric)",
        ),
        (
            "SELECT CASE WHEN a THEN 1 ELSE 0 END, EXISTS (SELECT 1), a IN (1, 2)",
            "SELECT CASE WHEN a THEN 1 ELSE 0 END, EXISTS (SELECT 1), a IN (1, 2)",
        ),
    ];
    for (sqlite, pg) in cases {
        assert_eq!(ok(sqlite), pg, "{sqlite}");
    }
    assert!(prepare_err("SELECT CAST(a AS DATE)").contains("CAST to date"));
}

// spec: specs/ont/store-pg.md#R20
#[test]
fn keeps_literals_and_identifiers() {
    assert_eq!(
        ok(
            "SELECT 'it''s json_extract(x) :a LIKE iif(' AS \"iif(\", `a b`, [c\"d] -- note\nFROM object_desk_task /* c */ WHERE 1"
        ),
        format!(
            "SELECT 'it''s json_extract(x) :a LIKE iif(' AS \"iif(\", \"a b\", \"c\"\"d\" FROM {T} WHERE 1"
        )
    );
    assert_eq!(
        ok("SELECT 'é', \"ü\" FROM \"object_desk_task\""),
        format!("SELECT 'é', \"ü\" FROM {T}")
    );
}

/// Every function of kind sql of the repository's corpus and work schemas.
fn repo_functions() -> Vec<(String, Schema, String, String, Vec<String>)> {
    let mut out = Vec::new();
    for (file, pg) in [
        ("corpus.schema.json", "corpus"),
        ("work.schema.json", "work"),
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../ontology")
            .join(file);
        let schema = Schema::parse(&std::fs::read(path).unwrap()).unwrap();
        for (name, def) in &schema.functions {
            if def.kind == FunctionKind::Sql {
                let order = def.parameters.keys().cloned().collect();
                out.push((
                    name.clone(),
                    schema.clone(),
                    pg.to_string(),
                    def.sql.clone(),
                    order,
                ));
            }
        }
    }
    out
}

// spec: specs/ont/store-pg.md#R15
// spec: specs/ont/store-pg.md#R16
// spec: specs/ont/store-pg.md#R18
#[test]
fn rewrites_every_corpus_and_work_function() {
    let all = repo_functions();
    assert!(all.len() >= 3, "the repository's functions of kind sql");
    for (name, schema, pg, sql, order) in &all {
        let t =
            translate_select(schema, pg, sql, order).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        for gone in ["json_extract(", "iif(", "printf(", "json_each(", ":"] {
            let outside: String = t.sql.split('\'').step_by(2).collect();
            assert!(!outside.contains(gone), "{name}: {gone} left in {}", t.sql);
        }
        assert!(t.sql.contains(&format!("\"{pg}\".\"object_")), "{name}");
        for (k, p) in t.params.iter().enumerate() {
            assert!(order.contains(p) || p == "now", "{name}: {p}");
            assert!(t.sql.contains(&format!("${}", k + 1)), "{name}: ${}", k + 1);
        }
    }
    let get = |n: &str| all.iter().find(|f| f.0 == n).unwrap();
    let (_, schema, pg, sql, order) = get("served_releases");
    assert_eq!(
        translate_select(schema, pg, sql, order).unwrap(),
        TranslatedSql {
            sql: "SELECT count(*) AS count FROM \"corpus\".\"object_search_release\" AS r WHERE r.status = 'published' AND ($1 IS NULL OR r._key != (CAST($1 AS jsonb) #>> '{native_key}')) AND NOT EXISTS (SELECT 1 FROM \"corpus\".\"object_search_release\" AS newer WHERE newer.status = 'published' AND (CAST(newer.replaces AS jsonb) #>> '{native_key}') = r._key)".into(),
            params: vec!["except".into()],
        }
    );
    let (_, schema, pg, sql, order) = get("release_gate");
    let gate = translate_select(schema, pg, sql, order).unwrap().sql;
    assert!(gate.starts_with("SELECT CASE WHEN EXISTS(SELECT 1 FROM \"corpus\".\"object_search_release\" AS c LEFT JOIN \"corpus\".\"object_search_release\" AS p ON p._key = (CAST(c.parent AS jsonb) #>> '{native_key}')"), "{gate}");
    assert!(gate.ends_with(" THEN 1 ELSE 0 END AS passed"), "{gate}");
    let (_, schema, pg, sql, order) = get("sql_write_set_overlap");
    let overlap = translate_select(schema, pg, sql, order).unwrap().sql;
    assert!(overlap.contains("AS x(value) ON TRUE JOIN \"work\".\"object_unit\" AS b ON a._key < b._key JOIN jsonb_array_elements_text("), "{overlap}");
    assert!(overlap.contains("x.value ILIKE '%/**' AND substr(CAST(y.value AS text), 1, length(CAST(x.value AS text)) - 2)"), "{overlap}");
    let (_, schema, pg, sql, order) = get("sql_cost_by_role");
    let cost = translate_select(schema, pg, sql, order).unwrap();
    assert!(
        cost.sql
            .contains("concat(round(CAST(coalesce(coalesce(sum("),
        "{}",
        cost.sql
    );
    assert!(
        cost.sql
            .contains("AS d(value) ON TRUE WHERE ($1 IS NULL OR"),
        "{}",
        cost.sql
    );
    assert_eq!(cost.params, ["since", "until"]);
}

// spec: specs/ont/store-pg.md#R18
// spec: specs/ont/store-pg.md#R19
#[test]
fn keeps_every_like_form_case_insensitive() {
    let cases = [
        ("SELECT a LIKE 'x%'", "SELECT a ILIKE 'x%'"),
        ("SELECT a NOT LIKE 'x%'", "SELECT a NOT ILIKE 'x%'"),
        (
            "SELECT a LIKE 'x!%%' ESCAPE '!'",
            "SELECT a ILIKE 'x!%%' ESCAPE '!'",
        ),
        (
            "SELECT a NOT LIKE 'x!%%' ESCAPE '!'",
            "SELECT a NOT ILIKE 'x!%%' ESCAPE '!'",
        ),
        ("SELECT like('x%', a)", "SELECT (a ILIKE 'x%')"),
        (
            "SELECT like('x!%%', a, '!')",
            "SELECT (a ILIKE 'x!%%' ESCAPE '!')",
        ),
    ];
    for (from, to) in cases {
        assert_eq!(ok(from), to, "{from}");
        let outside: String = ok(from).split('\'').step_by(2).collect();
        assert!(!outside.contains(" LIKE "), "{from}");
    }
}

// spec: specs/ont/store-pg.md#R26
#[test]
fn names_the_views_a_text_reads() {
    let order: Vec<String> = Vec::new();
    let (t, views) = translate_select_views(
        &desk(),
        "ont_desk",
        "SELECT a._key FROM object_desk_task AS a JOIN (SELECT _key FROM object_desk_task) AS b ON a._key = b._key",
        &order,
    )
    .unwrap();
    assert!(t.sql.starts_with(&format!(
        "SELECT a._key FROM {T} AS a JOIN (SELECT _key FROM {T}) AS b"
    )));
    assert_eq!(views.into_iter().collect::<Vec<_>>(), ["object_desk_task"]);
    assert!(
        translate_select_views(&desk(), "ont_desk", "SELECT 1", &order)
            .unwrap()
            .1
            .is_empty()
    );
}
