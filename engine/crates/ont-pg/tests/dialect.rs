//! The rewrite of functions of kind sql to PostgreSQL (`specs/ont/store-pg.md`
//! R15 to R20), on a synthetic schema and on every function of kind sql of
//! the corpus and work schemas.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use ont_core::schema::{FunctionKind, MAX_SQL_BYTES, PropertyType, ScalarType, Schema};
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
    assert!(prepare_err("SELECT title GLOB title FROM object_desk_task").contains("glob"));
    assert!(matches!(
        tr("SELECT title GLOB :p FROM object_desk_task", &["p"]),
        Err(SelectRefusal::Prepare(ref m)) if m.contains("glob")
    ));
    assert!(matches!(
        tr("SELECT title NOT GLOB :p FROM object_desk_task", &["p"]),
        Err(SelectRefusal::Prepare(ref m)) if m.contains("glob")
    ));
    assert!(prepare_err("SELECT title GLOB '[abc' FROM object_desk_task").contains("glob"));
    assert_eq!(
        ok("SELECT title GLOB 'a*' FROM object_desk_task"),
        "SELECT title ~ '(?s)^(?:a.*)$' FROM \"ont_desk\".\"object_desk_task\""
    );
    assert_eq!(
        ok("SELECT title NOT GLOB '*[^A-Za-z0-9._:-]*' FROM object_desk_task"),
        "SELECT title !~ '(?s)^(?:.*[^A-Za-z0-9._:\\-].*)$' FROM \"ont_desk\".\"object_desk_task\""
    );
    assert_eq!(
        ok("SELECT title GLOB 'a.b+c?()|\\\\d' FROM object_desk_task"),
        "SELECT title ~ '(?s)^(?:a\\.b\\+c.\\(\\)\\|\\\\\\\\d)$' FROM \"ont_desk\".\"object_desk_task\""
    );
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
        format!("jsonb_array_elements_text(CASE WHEN jsonb_typeof({x}) = 'array' THEN {x} END)")
    };
    let lat = |a: &str, x: &str| {
        format!(
            "LATERAL (SELECT {a}.value COLLATE \"C\" AS value FROM {} AS {a}(value)) AS {a}",
            each(x)
        )
    };
    assert_eq!(
        ok(
            "SELECT t._key, j.value FROM object_desk_task AS t LEFT JOIN json_each(coalesce(t.tags, '[]')) AS j WHERE j.value LIKE 'a%'"
        ),
        format!(
            "SELECT t._key, j.value FROM {T} AS t LEFT JOIN {} ON TRUE WHERE j.value ILIKE 'a%'",
            lat("j", "t.tags")
        )
    );
    assert_eq!(
        ok("SELECT value FROM object_desk_task, json_each(tags)"),
        format!(
            "SELECT value FROM {T}, {}",
            lat("json_each", "CAST(tags AS jsonb)")
        )
    );
    assert_eq!(
        ok(
            "SELECT x.value FROM object_desk_task t JOIN json_each(t.tags, '$.a[0]') x JOIN object_desk_task u ON u._key = x.value"
        ),
        format!(
            "SELECT x.value FROM {T} AS t JOIN {} ON TRUE JOIN {T} AS u ON u._key = x.value",
            lat("x", "(t.tags #> '{a,0}')")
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
            "SELECT 'it''s json_extract(x) :a LIKE iif(' AS \"iif(\", \"a b\", \"c\"\"d\" FROM {T} WHERE TRUE"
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
        for gone in [
            "json_extract(",
            "iif(",
            "printf(",
            "json_each(",
            ":",
            "chr(0)",
        ] {
            let outside: String = t.sql.split('\'').step_by(2).collect();
            let outside = if gone == "json_each(" {
                outside.replace(" AS json_each(value)", "")
            } else {
                outside
            };
            assert!(!outside.contains(gone), "{name}: {gone} left in {}", t.sql);
        }
        if sql.contains("object_") {
            assert!(t.sql.contains(&format!("\"{pg}\".\"object_")), "{name}");
        }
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
            sql: "WITH \"_ont_cte_0\" AS MATERIALIZED (SELECT \"replaces\", \"status\" FROM \"corpus\".\"object_search_release\" WHERE \"status\" = 'published') SELECT count(*) AS count FROM \"corpus\".\"object_search_release\" AS r WHERE r.status = 'published' AND ($1 IS NULL OR r._key != (CAST($1 AS jsonb) #>> '{native_key}')) AND NOT EXISTS (SELECT 1 FROM \"_ont_cte_0\" AS newer WHERE newer.status = 'published' AND (CAST(newer.replaces AS jsonb) #>> '{native_key}') = r._key)".into(),
            params: vec!["except".into()],
        }
    );
    let (_, schema, pg, sql, order) = get("release_gate");
    let gate = translate_select(schema, pg, sql, order).unwrap().sql;
    assert!(gate.starts_with("SELECT CASE WHEN EXISTS(SELECT 1 FROM \"corpus\".\"object_search_release\" AS c LEFT JOIN \"corpus\".\"object_search_release\" AS p ON p._key = (CAST(c.parent AS jsonb) #>> '{native_key}')"), "{gate}");
    assert!(gate.ends_with(" THEN 1 ELSE 0 END AS passed"), "{gate}");
    let overlap = work_sql(
        "SELECT a._key FROM (SELECT u._key, coalesce(u.repository, '') AS repo, coalesce(json_extract(u.intent, '$.native_key'), '') AS intent_key, u.write_set FROM object_unit AS u) AS a JOIN (SELECT u._key, coalesce(u.repository, '') AS repo, coalesce(json_extract(u.intent, '$.native_key'), '') AS intent_key, u.write_set FROM object_unit AS u) AS b ON a.repo = b.repo AND a._key < b._key AND a.intent_key <> b.intent_key JOIN json_each(a.write_set) AS x JOIN json_each(b.write_set) AS y WHERE x.value LIKE '%/**' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)",
        &[],
    )
    .sql;
    assert!(
        overlap.contains("ON a.repo = b.repo AND a._key < b._key AND a.intent_key <> b.intent_key JOIN LATERAL (SELECT x.value COLLATE \"C\" AS value FROM jsonb_array_elements_text("),
        "{overlap}"
    );
    assert!(overlap.contains("x.value ILIKE '%/**' AND substr(CAST(y.value AS text), 1, length(CAST(x.value AS text)) - 2)"), "{overlap}");
    let cost = work_sql(
        "SELECT r.role AS role, count(DISTINCT r._key) AS runs, printf('%.6f', coalesce(sum(coalesce(json_extract(d.value, '$.usd_micros'), r.settled_usd_micros, 0)), 0) / 1000000.0) AS usd, coalesce(sum(coalesce(json_extract(d.value, '$.messages'), 0)), 0) AS messages FROM object_run AS r LEFT JOIN json_each(coalesce(r.days, '[]')) AS d WHERE (:since IS NULL OR coalesce(json_extract(d.value, '$.day'), substr(r.started_at, 1, 10)) >= substr(:since, 1, 10)) AND (:until IS NULL OR coalesce(json_extract(d.value, '$.day'), substr(r.started_at, 1, 10)) <= substr(:until, 1, 10)) GROUP BY r.role ORDER BY coalesce(sum(coalesce(json_extract(d.value, '$.usd_micros'), r.settled_usd_micros, 0)), 0) DESC, role ASC",
        &["since", "until"],
    );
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

/// A schema with boolean properties: `flag_task.done` (boolean),
/// `flag_task.open` (value type of base boolean) and `flag_note.done`
/// (string).
fn flags() -> Schema {
    let v = json!({"format":"ontology-schema/v1","domain":"flag","version":1,
        "namespace":{"instance":"test","account":"root"},
        "value_types":{"yes_no":{"base":"boolean"}},
        "object_types":{
            "flag_task":{"owner":"ontology","primary_key":{"from":"$action_id"},
                "properties":{"done":{"type":"boolean","required":true},
                    "open":{"type":{"value_type":"yes_no"},"required":false},
                    "n":{"type":"integer","required":false},
                    "label":{"type":"string","required":false}}},
            "flag_note":{"owner":"ontology","primary_key":{"from":"$action_id"},
                "properties":{"done":{"type":"string","required":false}}}},
        "link_types":{}});
    Schema::parse(v.to_string().as_bytes()).unwrap()
}
fn flag(sql: &str) -> String {
    let order = vec!["a".to_string()];
    translate_select(&flags(), "ont_flag", sql, &order)
        .unwrap()
        .sql
}
const FT: &str = "\"ont_flag\".\"object_flag_task\"";
const FN: &str = "\"ont_flag\".\"object_flag_note\"";

/// The schema with every boolean property and value type made integer: the
/// views are the same, and the rule of R19 cannot fire.
fn without_booleans(schema: &Schema) -> Schema {
    let mut s = schema.clone();
    for v in s.value_types.values_mut() {
        if v.base == ScalarType::Boolean {
            v.base = ScalarType::Integer;
        }
    }
    for o in s.object_types.values_mut() {
        for p in o.properties.values_mut() {
            if p.ty == PropertyType::Scalar(ScalarType::Boolean) {
                p.ty = PropertyType::Scalar(ScalarType::Integer);
            }
        }
    }
    s
}

/// Whether a `json_extract` was cast to `numeric` (R18): a path literal
/// after `#>> ` and before ` AS numeric)`.
fn numeric_extract(sql: &str) -> bool {
    let parts: Vec<&str> = sql.split('\'').collect();
    (1..parts.len().saturating_sub(1))
        .step_by(2)
        .any(|i| parts[i - 1].ends_with("#>> ") && parts[i + 1].starts_with(" AS numeric)"))
}

fn repo_function(name: &str) -> TranslatedSql {
    let all = repo_functions();
    let (_, schema, pg, sql, order) = all.iter().find(|f| f.0 == name).unwrap();
    translate_select(schema, pg, sql, order).unwrap_or_else(|e| panic!("{name}: {e:?}"))
}

fn work_sql(sql: &str, params: &[&str]) -> TranslatedSql {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../ontology/work.schema.json");
    let schema = Schema::parse(&std::fs::read(path).unwrap()).unwrap();
    let order: Vec<String> = params.iter().map(|s| s.to_string()).collect();
    translate_select(&schema, "work", sql, &order).unwrap()
}

// spec: specs/ont/store-pg.md#R18
// spec: specs/ont/store-pg.md#R20
#[test]
fn json_extract_in_a_sum_is_numeric() {
    let n = "CAST(CAST(t.title AS jsonb) #>> '{n}' AS numeric)";
    let from = format!("FROM {T} AS t");
    let cases = [
        (
            "SELECT sum(json_extract(t.title, '$.n')) FROM object_desk_task AS t",
            format!("SELECT sum({n}) {from}"),
        ),
        (
            "SELECT AVG(json_extract(t.title, '$.n')) FROM object_desk_task AS t",
            format!("SELECT avg({n}) {from}"),
        ),
        (
            "SELECT total(json_extract(t.title, '$.n')) FROM object_desk_task AS t",
            format!("SELECT CAST(coalesce(sum({n}), 0) AS double precision) {from}"),
        ),
        (
            "SELECT sum(coalesce(json_extract(t.title, '$.n'), :a, 0)) FROM object_desk_task AS t",
            format!("SELECT sum(coalesce({n}, $1, 0)) {from}"),
        ),
        (
            "SELECT coalesce(sum(ifnull(json_extract(t.title, '$.n'), 0)), 0) FROM object_desk_task AS t",
            format!("SELECT coalesce(sum(coalesce({n}, 0)), 0) {from}"),
        ),
    ];
    for (sql, want) in &cases {
        assert_eq!(ok(sql), *want, "{sql}");
        assert!(numeric_extract(&ok(sql)), "{sql}");
    }
    // Any other use keeps the text of R18.
    let text = "(CAST(t.title AS jsonb) #>> '{n}')";
    for sql in [
        "SELECT json_extract(t.title, '$.n') FROM object_desk_task AS t",
        "SELECT sum(json_extract(t.title, '$.n') + 1) FROM object_desk_task AS t",
        "SELECT sum(CAST(json_extract(t.title, '$.n') AS INTEGER)) FROM object_desk_task AS t",
        "SELECT max(json_extract(t.title, '$.n')) FROM object_desk_task AS t",
        "SELECT count(json_extract(t.title, '$.n')) FROM object_desk_task AS t",
        "SELECT coalesce(json_extract(t.title, '$.n'), 0) FROM object_desk_task AS t",
        "SELECT sum(coalesce(t.due, 0)), sum(abs(json_extract(t.title, '$.n'))) FROM object_desk_task AS t",
        "SELECT sum(coalesce(json_extract(t.title, '$.n'), 0) + 1) FROM object_desk_task AS t",
        "SELECT 'sum(json_extract(t.title, ''$.n''))' FROM object_desk_task AS t",
    ] {
        let out = ok(sql);
        assert!(!numeric_extract(&out), "{sql}: {out}");
        assert!(!out.contains("AS numeric"), "{sql}: {out}");
        assert!(out.contains(text) || out.contains("'sum("), "{sql}: {out}");
    }
    let cost = work_sql(
        "SELECT r.role AS role, count(DISTINCT r._key) AS runs, printf('%.6f', coalesce(sum(coalesce(json_extract(d.value, '$.usd_micros'), r.settled_usd_micros, 0)), 0) / 1000000.0) AS usd, coalesce(sum(coalesce(json_extract(d.value, '$.messages'), 0)), 0) AS messages FROM object_run AS r LEFT JOIN json_each(coalesce(r.days, '[]')) AS d WHERE (:since IS NULL OR coalesce(json_extract(d.value, '$.day'), substr(r.started_at, 1, 10)) >= substr(:since, 1, 10)) AND (:until IS NULL OR coalesce(json_extract(d.value, '$.day'), substr(r.started_at, 1, 10)) <= substr(:until, 1, 10)) GROUP BY r.role ORDER BY coalesce(sum(coalesce(json_extract(d.value, '$.usd_micros'), r.settled_usd_micros, 0)), 0) DESC, role ASC",
        &["since", "until"],
    );
    assert_eq!(
        cost,
        TranslatedSql {
            sql: "SELECT r.role AS role, count(DISTINCT r._key) AS runs, concat(round(CAST(coalesce(coalesce(sum(coalesce(CAST(d.value #>> '{usd_micros}' AS numeric), r.settled_usd_micros, 0)), 0) / 1000000.0, 0) AS numeric), 6)) AS usd, coalesce(sum(coalesce(CAST(d.value #>> '{messages}' AS numeric), 0)), 0) AS messages FROM \"work\".\"object_run\" AS r LEFT JOIN jsonb_array_elements(CASE WHEN jsonb_typeof(r.days) = 'array' THEN r.days END) AS d(value) ON TRUE WHERE ($1 IS NULL OR coalesce((d.value #>> '{day}'), substr(CAST(r.started_at AS text), 1, 10)) >= substr(CAST($1 AS text), 1, 10)) AND ($2 IS NULL OR coalesce((d.value #>> '{day}'), substr(CAST(r.started_at AS text), 1, 10)) <= substr(CAST($2 AS text), 1, 10)) GROUP BY r.role ORDER BY coalesce(sum(coalesce(CAST(d.value #>> '{usd_micros}' AS numeric), r.settled_usd_micros, 0)), 0) DESC, role ASC".into(),
            params: vec!["since".into(), "until".into()],
        }
    );
}

// spec: specs/ont/store-pg.md#R19
#[test]
fn boolean_column_as_condition_compares_with_zero() {
    let cases = [
        (
            "SELECT 1 FROM object_flag_task AS f WHERE f.done",
            format!("SELECT 1 FROM {FT} AS f WHERE (f.done <> 0)"),
        ),
        (
            "SELECT CASE WHEN f.done THEN 'y' WHEN f.n > 0 THEN 'n' ELSE '' END FROM object_flag_task f",
            format!(
                "SELECT CASE WHEN (f.done <> 0) THEN 'y' WHEN f.n > 0 THEN 'n' ELSE '' END FROM {FT} AS f"
            ),
        ),
        (
            "SELECT 1 FROM object_flag_task AS f WHERE f.n > 0 AND f.open OR NOT f.done ORDER BY 1",
            format!(
                "SELECT 1 FROM {FT} AS f WHERE f.n > 0 AND (f.open <> 0) OR NOT (f.done <> 0) ORDER BY 1"
            ),
        ),
        (
            "SELECT 1 FROM object_flag_task AS f JOIN object_flag_task AS g ON g.done WHERE (f.n = 1 AND F.Done)",
            format!(
                "SELECT 1 FROM {FT} AS f JOIN {FT} AS g ON (g.done <> 0) WHERE (f.n = 1 AND (F.Done <> 0))"
            ),
        ),
        (
            "SELECT 1 FROM object_flag_task WHERE object_flag_task.done GROUP BY 1",
            format!("SELECT 1 FROM {FT} WHERE (object_flag_task.done <> 0) GROUP BY 1"),
        ),
        (
            "SELECT count(*) FROM object_flag_task AS f GROUP BY f.done HAVING f.done",
            format!("SELECT count(*) FROM {FT} AS f GROUP BY f.done HAVING (f.done <> 0)"),
        ),
    ];
    for (sql, want) in &cases {
        assert_eq!(flag(sql), *want, "{sql}");
    }
    // A column compared explicitly, written elsewhere, not boolean in every
    // type its alias names, or under an alias of something else is kept.
    for sql in [
        "SELECT f.done, f.open AS o FROM object_flag_task AS f",
        "SELECT 1 FROM object_flag_task AS f WHERE f.done = 1",
        "SELECT 1 FROM object_flag_task AS f WHERE f.done IS NULL",
        "SELECT 1 FROM object_flag_task AS f WHERE f.done <> 0 AND f.open == 1",
        "SELECT 1 FROM object_flag_task AS f WHERE f.n BETWEEN 0 AND f.done",
        "SELECT 1 FROM object_flag_task AS f WHERE f.n AND f.label",
        "SELECT 1 FROM object_flag_task AS f WHERE f.done + 0 > 0",
        "SELECT CASE f.n WHEN f.done THEN 'y' END FROM object_flag_task AS f",
        "SELECT 1 FROM object_flag_task AS a WHERE a.done UNION ALL SELECT 1 FROM object_flag_note AS a WHERE a.done",
        "SELECT 1 AS f FROM object_flag_task AS f WHERE f.done",
        "SELECT 1 FROM object_flag_task AS f WHERE f.done AND EXISTS (SELECT 1 FROM json_each(f.label) AS f)",
        "SELECT 1 FROM object_flag_task AS f WHERE 'f.done' = \"f\".done",
    ] {
        let out = flag(sql);
        assert!(!out.contains("<> 0)"), "{sql}: {out}");
    }
    assert_eq!(
        flag("SELECT 1 FROM object_flag_task AS f WHERE f.n IS NOT f.done"),
        format!("SELECT 1 FROM {FT} AS f WHERE f.n IS DISTINCT FROM f.done")
    );
    assert_eq!(
        flag("SELECT 1 FROM object_flag_note AS n WHERE n.done = 'x'"),
        format!("SELECT 1 FROM {FN} AS n WHERE n.done = 'x'")
    );
    let all = repo_functions();
    let (_, schema, pg, sql, order) = all.iter().find(|f| f.0 == "sql_merge_flow").unwrap();
    let merge = translate_select(schema, pg, sql, order).unwrap();
    let kept = translate_select(&without_booleans(schema), pg, sql, order).unwrap();
    assert!(
        merge.sql.contains("SELECT 'overlap', CASE WHEN (m.overlap_guarded <> 0) THEN 'guarded' WHEN m.overlap_files > 0 THEN 'files' ELSE 'none' END, count(*), 0 FROM \"work\".\"object_merge\" AS m WHERE m.outcome = 'landed'"),
        "{}",
        merge.sql
    );
    assert_eq!(
        merge.sql,
        kept.sql.replace(
            "CASE WHEN m.overlap_guarded THEN",
            "CASE WHEN (m.overlap_guarded <> 0) THEN"
        )
    );
    assert_eq!(merge.sql.matches("<> 0)").count(), 1, "{}", merge.sql);
    assert_eq!(merge.params, ["repository", "since", "until"]);
}

// spec: specs/ont/store-pg.md#R17
#[test]
fn json_each_key_is_the_zero_based_index() {
    let tags =
        "jsonb_array_elements_text(CASE WHEN jsonb_typeof(t.tags) = 'array' THEN t.tags END)";
    let keyed = |a: &str| {
        format!(
            "LATERAL (SELECT {a}.value COLLATE \"C\" AS value, {a}.ordinality - 1 AS key FROM {tags} WITH ORDINALITY AS {a}(value, ordinality)) AS {a}"
        )
    };
    let unkeyed = |a: &str| {
        format!(
            "LATERAL (SELECT {a}.value COLLATE \"C\" AS value FROM {tags} AS {a}(value)) AS {a}"
        )
    };
    assert_eq!(
        ok(
            "SELECT d.key, d.value FROM object_desk_task AS t JOIN json_each(t.tags) AS d ORDER BY d.key"
        ),
        format!(
            "SELECT d.key, d.value FROM {T} AS t JOIN {} ON TRUE ORDER BY d.key",
            keyed("d")
        )
    );
    assert_eq!(
        ok(
            "SELECT (SELECT e.value FROM json_each(t.tags) e WHERE e.key > 0 ORDER BY e.key LIMIT 1) FROM object_desk_task AS t"
        ),
        format!(
            "SELECT (SELECT e.value FROM {} WHERE e.key > 0 ORDER BY e.key LIMIT 1) FROM {T} AS t",
            keyed("e")
        )
    );
    // A json_each whose `.key` is not named keeps its form (with COLLATE "C").
    assert_eq!(
        ok("SELECT d.value FROM object_desk_task AS t JOIN json_each(t.tags) AS d ORDER BY t.key"),
        format!(
            "SELECT d.value FROM {T} AS t JOIN {} ON TRUE ORDER BY t.key",
            unkeyed("d")
        )
    );
    assert_eq!(
        ok("SELECT 'd.key', d.value FROM object_desk_task AS t, json_each(t.tags) AS d"),
        format!("SELECT 'd.key', d.value FROM {T} AS t, {}", unkeyed("d"))
    );
    let next = work_sql(
        "SELECT (SELECT d.value FROM json_each(a.depends_on) AS d ORDER BY d.key ASC LIMIT 1)AS dep_key FROM object_unit AS a JOIN json_each(a.write_set) AS y JOIN json_each(a.write_set) AS x WHERE x.value = y.value",
        &[],
    );
    assert!(
        next.sql
            .contains("WITH ORDINALITY AS d(value, ordinality)) AS d")
            && next.sql.contains("ORDER BY d.key ASC LIMIT 1)AS dep_key"),
        "{}",
        next.sql
    );
    assert_eq!(next.sql.matches("ORDINALITY").count(), 1, "{}", next.sql);
    assert!(
        next.sql.contains(
            "AS y(value)) AS y ON TRUE JOIN LATERAL (SELECT x.value COLLATE \"C\" AS value FROM jsonb_array_elements_text("
        ),
        "{}",
        next.sql
    );
}

// spec: specs/ont/store-pg.md#R17
// spec: specs/ont/store-pg.md#R18
// spec: specs/ont/store-pg.md#R19
// spec: specs/ont/store-pg.md#R20
#[test]
fn the_three_rules_fire_on_their_functions_only() {
    let fire = ["sql_merge_flow"];
    let all = repo_functions();
    for f in fire {
        assert!(all.iter().any(|a| a.0 == f), "{f}");
    }
    for (name, schema, pg, sql, order) in &all {
        let t = translate_select(schema, pg, sql, order).unwrap();
        let kept = translate_select(&without_booleans(schema), pg, sql, order).unwrap();
        let outside: String = t.sql.split('\'').step_by(2).collect();
        let fired = [
            outside.to_ascii_lowercase().contains("ordinality"),
            numeric_extract(&t.sql),
            t != kept,
        ];
        let want = [false, false, name == "sql_merge_flow"];
        assert_eq!(fired, want, "{name}: {}", t.sql);
        assert_eq!(t.params, kept.params, "{name}");
    }
    let ord = work_sql(
        "SELECT d.value FROM object_unit AS u JOIN json_each(u.depends_on) AS d ORDER BY d.key",
        &[],
    );
    assert!(
        ord.sql.to_ascii_lowercase().contains("ordinality"),
        "{}",
        ord.sql
    );
    let num = work_sql(
        "SELECT sum(json_extract(d.value, '$.usd_micros')) FROM object_run AS r LEFT JOIN json_each(coalesce(r.days, '[]')) AS d",
        &[],
    );
    assert!(numeric_extract(&num.sql), "{}", num.sql);
}

// spec: specs/ont/store-pg.md#R19
#[test]
fn translates_sqlite_glob_character_classes_and_rejects_compound_patterns() {
    let cases = [
        ("[a-b-c]", "(?s)^(?:[a-b\\-c])$"),
        ("[a-b-c-d]", "(?s)^(?:[a-b\\-c-d])$"),
        ("[a-b--0]", "(?s)^(?:[a-b\\--0])$"),
        ("[[:alpha:]]", "(?s)^(?:[\\[:alpha:]\\])$"),
        ("[^a-z]", "(?s)^(?:[^a-z])$"),
        ("[]a]", "(?s)^(?:[\\]a])$"),
        ("[^]a]", "(?s)^(?:[^\\]a])$"),
        ("[]-a]", "(?s)^(?:[\\]\\-a])$"),
        ("[!a]", "(?s)^(?:[!a])$"),
        ("[-]", "(?s)^(?:[\\-])$"),
        ("[a-]", "(?s)^(?:[a\\-])$"),
        ("[-a]", "(?s)^(?:[\\-a])$"),
        ("[z-a]", "(?s)^(?:[z])$"),
        ("[a-a]", "(?s)^(?:[a])$"),
        ("[^^]", "(?s)^(?:[^\\^])$"),
        ("[\\-a]", "(?s)^(?:[\\\\-a])$"),
        ("[a-\\]", "(?s)^(?:[a])$"),
        ("*[^A-Za-z0-9._:/-]*", "(?s)^(?:.*[^A-Za-z0-9._:/\\-].*)$"),
    ];
    for (pat, want) in cases {
        assert_eq!(
            ok(&format!("SELECT title GLOB '{pat}' FROM object_desk_task")),
            format!("SELECT title ~ '{want}' FROM {T}"),
            "{pat}"
        );
    }
    for bad in ["[]", "[^]", "[a-"] {
        assert!(
            prepare_err(&format!("SELECT title GLOB '{bad}' FROM object_desk_task"))
                .contains("unterminated"),
            "{bad}"
        );
    }
    for sql in [
        "SELECT 'ab' GLOB 'a' || 'b'",
        "SELECT 'ab' NOT GLOB 'a' || 'b'",
        "SELECT 'ab' GLOB 'a' + 'b'",
        "SELECT 'ab' GLOB 'a' 'b'",
        "SELECT 'ab' GLOB 'a' COLLATE BINARY",
        "SELECT 'ab' GLOB 'a' ESCAPE '!'",
        "SELECT 'ab' GLOB col FROM object_desk_task",
        "SELECT 'ab' GLOB lower('x')",
        "SELECT 'ab' GLOB CASE WHEN 1 THEN 'a' ELSE 'b' END",
        "SELECT 'ab' GLOB ('a')",
    ] {
        assert!(prepare_err(sql).contains("glob"), "{sql}");
    }
    for (sql, want) in [
        (
            "SELECT 'a' GLOB 'a' AS g FROM object_desk_task",
            format!("SELECT 'a' ~ '(?s)^(?:a)$' AS g FROM {T}"),
        ),
        (
            "SELECT CASE WHEN title GLOB 'a*' THEN 1 ELSE 0 END FROM object_desk_task",
            format!("SELECT CASE WHEN title ~ '(?s)^(?:a.*)$' THEN 1 ELSE 0 END FROM {T}"),
        ),
        (
            "SELECT 1 FROM object_desk_task WHERE title GLOB 'a' AND title NOT GLOB 'b'",
            format!("SELECT 1 FROM {T} WHERE title ~ '(?s)^(?:a)$' AND title !~ '(?s)^(?:b)$'"),
        ),
        (
            "SELECT 1 FROM object_desk_task ORDER BY 'a' GLOB 'a' DESC, 'b' GLOB 'b' ASC",
            format!("SELECT 1 FROM {T} ORDER BY 'a' ~ '(?s)^(?:a)$' DESC, 'b' ~ '(?s)^(?:b)$' ASC"),
        ),
    ] {
        assert_eq!(ok(sql), want, "{sql}");
    }
}

// spec: specs/ont/store-pg.md#R18
#[test]
fn handles_char_zero_without_emitting_chr_zero() {
    assert_eq!(
        ok("SELECT instr(title, char(0)) FROM object_desk_task"),
        format!("SELECT CASE WHEN (title) IS NULL THEN NULL ELSE 0 END FROM {T}")
    );
    assert_eq!(
        ok("SELECT instr(title, char(0x0)) = 0 FROM object_desk_task"),
        format!("SELECT CASE WHEN (title) IS NULL THEN NULL ELSE 0 END = 0 FROM {T}")
    );
    assert_eq!(
        ok("SELECT instr(title, char(65)) FROM object_desk_task"),
        format!("SELECT strpos(CAST(title AS text), CAST(concat(chr(65)) AS text)) FROM {T}")
    );
    for bad in [
        "SELECT char(0)",
        "SELECT char(00)",
        "SELECT char(0x0)",
        "SELECT char(72, 0, 105)",
        "SELECT replace(title, char(0), '') FROM object_desk_task",
    ] {
        assert!(prepare_err(bad).contains("char(0)"), "{bad}");
    }
}

// spec: specs/ont/store-pg.md#R18
#[test]
fn rewrites_length_cast_blob_to_utf8_octet_length() {
    assert_eq!(
        ok("SELECT length(CAST(title AS BLOB)) FROM object_desk_task"),
        format!("SELECT octet_length(convert_to(CAST(title AS text), 'UTF8')) FROM {T}")
    );
    assert_eq!(
        ok("SELECT length(CAST(coalesce(title, '') AS BLOB)) FROM object_desk_task"),
        format!(
            "SELECT octet_length(convert_to(CAST(coalesce(title, '') AS text), 'UTF8')) FROM {T}"
        )
    );
    assert_eq!(
        ok("SELECT length(CAST(title AS TEXT)) FROM object_desk_task"),
        format!("SELECT length(CAST(CAST(title AS text) AS text)) FROM {T}")
    );
    assert_eq!(
        ok("SELECT length(CAST(title AS BLOB) || 'a') FROM object_desk_task"),
        format!("SELECT length(CAST(CAST(title AS bytea) || 'a' AS text)) FROM {T}")
    );
    let valid = repo_function("sql_front_door");
    assert!(
        valid
            .sql
            .contains("octet_length(convert_to(CAST(r.body AS text), 'UTF8'))"),
        "{}",
        valid.sql
    );
    let amendments = work_sql(
        "SELECT length(CAST(coalesce(d.statement, '') AS BLOB)) AS statement_bytes FROM object_decision AS d",
        &[],
    );
    assert!(
        amendments
            .sql
            .contains("octet_length(convert_to(CAST(coalesce(d.statement, '') AS text), 'UTF8')) AS statement_bytes"),
        "{}",
        amendments.sql
    );
}

fn link_desk() -> Schema {
    let v = json!({
        "format": "ontology-schema/v1",
        "domain": "desk",
        "version": 1,
        "namespace": {"instance": "test", "account": "root"},
        "object_types": {
            "item": {
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "properties": {
                    "title": {"type": "string", "required": true},
                    "state": {"type": "string", "required": false},
                    "parent": {"type": {"ref": "item"}, "required": false}
                }
            }
        },
        "link_types": {
            "child_of": {
                "cardinality": "many_to_one",
                "from": "item",
                "to": "item",
                "via": "parent",
                "names": {"forward": "parent_item", "reverse": "child_items"}
            }
        }
    });
    Schema::parse(v.to_string().as_bytes()).unwrap()
}

// spec: specs/ont/store-pg.md#R15
// spec: specs/ont/store-pg.md#R17
// spec: specs/ont/store-pg.md#R26
#[test]
fn hoists_correlated_and_repeated_non_pk_subqueries_into_materialized_ctes() {
    let s = desk();
    let order = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();

    // P1 correlated subquery with minimal column projection and preserved params.
    let p1 = translate_select_views(
        &s,
        "ont_desk",
        "SELECT d._key FROM object_desk_task AS d WHERE d.title = :b AND EXISTS (SELECT 1 FROM object_desk_task AS u WHERE u.title = d.title AND u.due > :a)",
        &order(&["a", "b"]),
    )
    .unwrap();
    assert_eq!(
        p1.0.sql,
        "WITH \"_ont_cte_0\" AS MATERIALIZED (SELECT \"due\", \"title\" FROM \"ont_desk\".\"object_desk_task\") SELECT d._key FROM \"ont_desk\".\"object_desk_task\" AS d WHERE d.title = $2 AND EXISTS (SELECT 1 FROM \"_ont_cte_0\" AS u WHERE u.title = d.title AND u.due > $1)"
    );
    assert_eq!(p1.0.params, ["a", "b"]);
    assert_eq!(p1.1.into_iter().collect::<Vec<_>>(), ["object_desk_task"]);

    // P2 repeated uncorrelated non-PK subqueries across distinct scopes hoist once.
    let p2 = translate_select(
        &s,
        "ont_desk",
        "SELECT (SELECT count(*) FROM object_desk_task AS t WHERE t.title = :a), (SELECT count(*) FROM object_desk_task AS t2 WHERE t2.due = :b)",
        &order(&["a", "b"]),
    )
    .unwrap();
    assert_eq!(
        p2.sql,
        "WITH \"_ont_cte_0\" AS MATERIALIZED (SELECT \"due\", \"title\" FROM \"ont_desk\".\"object_desk_task\") SELECT (SELECT count(*) FROM \"_ont_cte_0\" AS t WHERE t.title = $1), (SELECT count(*) FROM \"_ont_cte_0\" AS t2 WHERE t2.due = $2)"
    );
    assert_eq!(p2.params, ["a", "b"]);

    // Single uncorrelated subquery (even self-joined twice in one scope) stays inline.
    let single = translate_select(
        &s,
        "ont_desk",
        "SELECT EXISTS (SELECT 1 FROM object_desk_task AS a JOIN object_desk_task AS b ON a._key = b._key)",
        &[],
    )
    .unwrap();
    assert!(!single.sql.starts_with("WITH "), "{}", single.sql);

    // P3 PK-pinned subqueries stay inline; top-level OR disables pinning; parens/CASE OR keeps pinning.
    for pinned in [
        "SELECT (SELECT t.title FROM object_desk_task AS t WHERE t._key = :a), (SELECT t2.title FROM object_desk_task AS t2 WHERE t2._key = :b)",
        "SELECT (SELECT t.title FROM object_desk_task AS t WHERE t._key = 'k1'), (SELECT t2.title FROM object_desk_task AS t2 WHERE t2._key = 42)",
        "SELECT (SELECT t.title FROM object_desk_task AS t WHERE t._key = :a AND (t.title = 'x' OR t.title = 'y')), (SELECT t2.title FROM object_desk_task AS t2 WHERE t2._key = :b AND CASE WHEN t2.due = 1 OR t2.due = 2 THEN 1 ELSE 0 END = 1)",
    ] {
        let out = translate_select(&s, "ont_desk", pinned, &order(&["a", "b"])).unwrap();
        assert!(!out.sql.starts_with("WITH "), "{pinned}: {}", out.sql);
    }
    let or_unpinned = translate_select(
        &s,
        "ont_desk",
        "SELECT (SELECT count(*) FROM object_desk_task AS t WHERE t._key = :a OR t.title = 'x'), (SELECT count(*) FROM object_desk_task AS t2 WHERE t2._key = :b OR t2.title = 'y')",
        &order(&["a", "b"]),
    )
    .unwrap();
    assert!(
        or_unpinned
            .sql
            .starts_with("WITH \"_ont_cte_0\" AS MATERIALIZED (SELECT \"_key\", \"title\" FROM "),
        "{}",
        or_unpinned.sql
    );

    // Unaliased view appends AS "<view>" and empty projection uses "_key" (object_*) / "_from_key" (link_*).
    let unaliased = translate_select(
        &s,
        "ont_desk",
        "SELECT (SELECT count(*) FROM object_desk_task), (SELECT count(*) FROM object_desk_task)",
        &[],
    )
    .unwrap();
    assert_eq!(
        unaliased.sql,
        "WITH \"_ont_cte_0\" AS MATERIALIZED (SELECT \"_key\" FROM \"ont_desk\".\"object_desk_task\") SELECT (SELECT count(*) FROM \"_ont_cte_0\" AS \"object_desk_task\"), (SELECT count(*) FROM \"_ont_cte_0\" AS \"object_desk_task\")"
    );

    let ls = link_desk();
    let link_empty = translate_select(
        &ls,
        "ont_desk",
        "SELECT (SELECT count(*) FROM link_child_of), (SELECT count(*) FROM link_child_of)",
        &[],
    )
    .unwrap();
    assert_eq!(
        link_empty.sql,
        "WITH \"_ont_cte_0\" AS MATERIALIZED (SELECT \"_from_key\" FROM \"ont_desk\".\"link_child_of\") SELECT (SELECT count(*) FROM \"_ont_cte_0\" AS \"link_child_of\"), (SELECT count(*) FROM \"_ont_cte_0\" AS \"link_child_of\")"
    );

    // CTE name collision skips existing identifiers in the query.
    let collide = translate_select(
        &s,
        "ont_desk",
        "SELECT (SELECT count(*) FROM object_desk_task AS _ont_cte_0), (SELECT count(*) FROM object_desk_task AS _ont_cte_1)",
        &[],
    )
    .unwrap();
    assert!(
        collide
            .sql
            .starts_with("WITH \"_ont_cte_2\" AS MATERIALIZED "),
        "{}",
        collide.sql
    );

    // SELECT * and alias.* expand all view columns.
    let star = translate_select(
        &s,
        "ont_desk",
        "SELECT (SELECT t._key FROM (SELECT 1) AS x WHERE EXISTS (SELECT * FROM object_desk_task AS t WHERE t.title = 'a')), (SELECT count(*) FROM object_desk_task AS u)",
        &[],
    )
    .unwrap();
    assert!(
        star.sql.contains(
            "SELECT \"_key\", \"_revision\", \"_scope\", \"_sequence\", \"due\", \"tags\", \"title\" FROM \"ont_desk\".\"object_desk_task\""
        ),
        "{}",
        star.sql
    );
    let alias_star = translate_select(
        &s,
        "ont_desk",
        "SELECT (SELECT count(*) FROM object_desk_task AS t WHERE EXISTS (SELECT t.*)), (SELECT count(*) FROM object_desk_task AS u)",
        &[],
    )
    .unwrap();
    assert!(
        alias_star.sql.contains(
            "SELECT \"_key\", \"_revision\", \"_scope\", \"_sequence\", \"due\", \"tags\", \"title\" FROM \"ont_desk\".\"object_desk_task\""
        ),
        "{}",
        alias_star.sql
    );

    // NULL / empty / ORDER BY / LIMIT 1 subqueries remain unflattened with CTEs.
    let lim = translate_select(
        &s,
        "ont_desk",
        "SELECT coalesce((SELECT t.title FROM object_desk_task AS t WHERE t.due > d.due ORDER BY t.due DESC, t._key ASC LIMIT 1), '') FROM object_desk_task AS d",
        &[],
    )
    .unwrap();
    assert_eq!(
        lim.sql,
        "WITH \"_ont_cte_0\" AS MATERIALIZED (SELECT \"_key\", \"due\", \"title\" FROM \"ont_desk\".\"object_desk_task\") SELECT coalesce((SELECT t.title FROM \"_ont_cte_0\" AS t WHERE t.due > d.due ORDER BY t.due DESC, t._key ASC LIMIT 1), '') FROM \"ont_desk\".\"object_desk_task\" AS d"
    );

    // Shadowing: inner alias shadows outer alias; nested unshadowed ref correlates ancestor chain.
    let shadow = translate_select(
        &s,
        "ont_desk",
        "SELECT d._key FROM object_desk_task AS d WHERE EXISTS (SELECT 1 FROM object_desk_task AS d WHERE d.title = 'x')",
        &[],
    )
    .unwrap();
    assert!(!shadow.sql.starts_with("WITH "), "{}", shadow.sql);

    let nested = translate_select(
        &ls,
        "ont_desk",
        "SELECT a._key FROM object_item AS a WHERE EXISTS (SELECT 1 FROM object_item AS b WHERE b.state = 'open' AND EXISTS (SELECT 1 FROM link_child_of AS l WHERE l._from_key = b._key AND l._to_key = a._key))",
        &[],
    )
    .unwrap();
    assert_eq!(
        nested.sql,
        "WITH \"_ont_cte_0\" AS MATERIALIZED (SELECT \"_from_key\", \"_to_key\" FROM \"ont_desk\".\"link_child_of\"), \"_ont_cte_1\" AS MATERIALIZED (SELECT \"_key\", \"state\" FROM \"ont_desk\".\"object_item\" WHERE \"state\" = 'open') SELECT a._key FROM \"ont_desk\".\"object_item\" AS a WHERE EXISTS (SELECT 1 FROM \"_ont_cte_1\" AS b WHERE b.state = 'open' AND EXISTS (SELECT 1 FROM \"_ont_cte_0\" AS l WHERE l._from_key = b._key AND l._to_key = a._key))"
    );

    // UNION ALL branches keep independent alias scopes.
    let union_branch = translate_select(
        &ls,
        "ont_desk",
        "SELECT x._key FROM object_item AS x UNION ALL SELECT x._from_key FROM link_child_of AS x WHERE EXISTS (SELECT 1 FROM object_item AS y WHERE y._key = x._to_key)",
        &[],
    )
    .unwrap();
    assert_eq!(
        union_branch.sql,
        "WITH \"_ont_cte_0\" AS MATERIALIZED (SELECT \"_key\" FROM \"ont_desk\".\"object_item\") SELECT x._key FROM \"ont_desk\".\"object_item\" AS x UNION ALL SELECT x._from_key FROM \"ont_desk\".\"link_child_of\" AS x WHERE EXISTS (SELECT 1 FROM \"_ont_cte_0\" AS y WHERE y._key = x._to_key)"
    );

    // NATURAL JOIN scopes are never hoisted with narrowed projections.
    for nat in [
        "SELECT d._key FROM object_desk_task AS d WHERE EXISTS (SELECT 1 FROM object_desk_task AS a NATURAL JOIN object_desk_task AS b WHERE a.title = d.title)",
        "SELECT (SELECT count(*) FROM object_desk_task AS a NATURAL JOIN object_desk_task AS b), (SELECT count(*) FROM object_desk_task AS c)",
        "SELECT d._key FROM object_desk_task AS d WHERE EXISTS (SELECT 1 FROM (object_desk_task AS a NATURAL LEFT JOIN object_desk_task AS b) WHERE a.title = d.title)",
    ] {
        let out = translate_select(&s, "ont_desk", nat, &[]).unwrap();
        assert!(!out.sql.starts_with("WITH "), "{nat}: {}", out.sql);
    }
}

// spec: specs/ont/store-pg.md#R17
// spec: specs/ont/store-pg.md#R26
#[test]
fn work_and_corpus_cte_hoisting_preserves_inline_and_pk_paths() {
    // Non-subquery and single uncorrelated functions stay unchanged without WITH.
    for name in [
        "release_gate",
        "sql_archives_pending_prune",
        "sql_merge_flow",
        "sql_units_owing_use",
    ] {
        let f = repo_function(name);
        assert!(!f.sql.starts_with("WITH "), "{name}: {}", f.sql);
    }

    // P1: sql_front_door reads object_unit, object_hold, object_finding, object_intent.
    let brief = repo_function("sql_front_door");
    assert!(
        brief.sql.contains("FROM \"work\".\"object_unit\" AS u"),
        "{}",
        brief.sql
    );
    assert!(
        brief.sql.contains("FROM \"work\".\"object_hold\""),
        "{}",
        brief.sql
    );
    assert!(
        brief.sql.contains("FROM \"work\".\"object_finding\""),
        "{}",
        brief.sql
    );
    assert!(
        brief.sql.contains("FROM \"work\".\"object_intent\""),
        "{}",
        brief.sql
    );
    assert_eq!(brief.params, ["directory", "limit", "now"]);

    // P1: sql_units_owing_use rewrites single-table PK NOT EXISTS into an InitPlan = ANY(ARRAY(...)).
    let owing = repo_function("sql_units_owing_use");
    assert!(
        owing.sql.contains(
            "NOT coalesce(((CAST(u.intent AS jsonb) #>> '{native_key}')) = ANY(ARRAY(SELECT i._key FROM \"work\".\"object_intent\" AS i WHERE i.status IN ('met', 'retired'))), FALSE)"
        ),
        "{}",
        owing.sql
    );
    assert!(
        !owing.sql.starts_with("WITH "),
        "sql_units_owing_use should not materialize object_intent: {}",
        owing.sql
    );

    // P2: a query referencing object_review and object_unit twice hoists both into materialized CTEs.
    let relevels = work_sql(
        "SELECT (SELECT count(*) FROM object_review), (SELECT count(*) FROM object_review), (SELECT count(*) FROM object_unit), (SELECT count(*) FROM object_unit)",
        &[],
    );
    assert!(
        relevels
            .sql
            .starts_with("WITH \"_ont_cte_0\" AS MATERIALIZED (")
            && relevels.sql.contains("FROM \"work\".\"object_review\")")
            && relevels.sql.contains("FROM \"work\".\"object_unit\")"),
        "{}",
        relevels.sql
    );

    // P3: PK-pinned lookups (object_host in sql_check_host) and uncorrelated ref-nk-pinned lookups
    // (object_hold in sql_check_host) stay inline to use PK / idx_ont_<type>_<ref>_nk indexes directly.
    for (name, inline_views) in [("sql_check_host", &["object_host", "object_hold"][..])] {
        let f = repo_function(name);
        let body = if let Some((cte_head, body)) = f.sql.split_once(" SELECT ") {
            for v in inline_views {
                assert!(
                    !cte_head.contains(&format!("\"work\".\"{v}\"")),
                    "{name} hoisted index-pinned {v}: {cte_head}"
                );
            }
            body
        } else {
            f.sql.as_str()
        };
        for v in inline_views {
            assert!(
                body.contains(&format!("FROM \"work\".\"{v}\"")),
                "{name}: {body}"
            );
        }
    }

    // types_read retains hoisted views on sql_front_door.
    let all = repo_functions();
    let (_, schema, pg, sql, order) = all.iter().find(|f| f.0 == "sql_front_door").unwrap();
    let (_, views) = translate_select_views(schema, pg, sql, order).unwrap();
    assert!(views.contains("object_unit"), "{views:?}");
    assert!(views.contains("object_intent"), "{views:?}");
    assert!(views.contains("object_hold"), "{views:?}");
}

// spec: specs/ont/store-pg.md#R17
// spec: specs/ont/store-pg.md#R18
// spec: specs/ont/store-pg.md#R19
#[test]
fn parity_v51_dialect_rules() {
    // 1. json_each.type maps JSONB types to SQLite type names (standalone and with .key).
    let typed = ok("SELECT je.value, je.type FROM json_each(:a) AS je WHERE je.type = 'text'");
    assert!(typed.contains("jsonb_array_elements("), "{typed}");
    assert!(typed.contains("WHEN 'string' THEN 'text'"), "{typed}");
    assert!(typed.contains("WHEN 'boolean' THEN CASE WHEN je.elem = CAST('true' AS jsonb) THEN 'true' ELSE 'false' END"), "{typed}");
    assert!(typed.contains("THEN 'integer' ELSE 'real'"), "{typed}");
    assert!(typed.contains("COLLATE \"C\" AS value"), "{typed}");
    assert!(typed.contains("AS type FROM"), "{typed}");
    assert!(!typed.contains("ORDINALITY"), "{typed}");

    let keyed_typed =
        ok("SELECT je.key, je.value, je.type FROM json_each(:a) AS je WHERE je.type = 'text'");
    assert!(
        keyed_typed.contains("WITH ORDINALITY AS je(elem, ordinality)"),
        "{keyed_typed}"
    );
    assert!(
        keyed_typed.contains("je.ordinality - 1 AS key"),
        "{keyed_typed}"
    );

    // 2. Integer literals in whole-boolean position become TRUE/FALSE.
    assert_eq!(
        ok("SELECT 1 FROM object_desk_task AS t LEFT JOIN object_desk_task AS u ON 1 WHERE 0"),
        format!("SELECT 1 FROM {T} AS t LEFT JOIN {T} AS u ON TRUE WHERE FALSE")
    );
    assert_eq!(
        ok(
            "SELECT 1 FROM object_desk_task AS t JOIN object_desk_task AS u ON 1 = 1 WHERE CASE t.due WHEN 1 THEN 1 ELSE 0 END = 1"
        ),
        format!(
            "SELECT 1 FROM {T} AS t JOIN {T} AS u ON 1 = 1 WHERE CASE t.due WHEN 1 THEN 1 ELSE 0 END = 1"
        )
    );
    assert_eq!(
        ok("SELECT CASE WHEN 1 THEN 'a' ELSE 'b' END FROM object_desk_task"),
        format!("SELECT CASE WHEN TRUE THEN 'a' ELSE 'b' END FROM {T}")
    );

    // 3. iif mixing jsonb column with text param casts jsonb branch(es) to text.
    let mixed = tr(
        "SELECT iif(:a IS NULL, :b, t.tags) FROM object_desk_task AS t",
        &["a", "b"],
    )
    .unwrap()
    .sql;
    assert_eq!(
        mixed,
        format!("SELECT CASE WHEN $1 IS NULL THEN $2 ELSE CAST(t.tags AS text) END FROM {T} AS t")
    );
    // Pure jsonb + NULL stays jsonb.
    let pure_jsonb = tr(
        "SELECT iif(:a IS NULL, NULL, t.tags) FROM object_desk_task AS t",
        &["a"],
    )
    .unwrap()
    .sql;
    assert_eq!(
        pure_jsonb,
        format!("SELECT CASE WHEN $1 IS NULL THEN NULL ELSE t.tags END FROM {T} AS t")
    );

    // 4. Work schema shapes: json_each.type, ON 1, iif returning NULL/jsonb, LIMIT 1 IS NOT NULL, and sql_units_owing_use.
    let depth = work_sql(
        "SELECT count(*) FROM json_each(:intents) AS je WHERE je.type = 'text'",
        &["intents"],
    );
    assert!(
        depth.sql.contains("AS type FROM jsonb_array_elements("),
        "{}",
        depth.sql
    );
    let cap = work_sql(
        "SELECT (SELECT count(*) FROM object_unit AS u WHERE u.state IN ('ready', 'running')) FROM (SELECT 1 AS one FROM (SELECT 1 AS x) AS o LEFT JOIN (SELECT w._key FROM object_wave AS w WHERE EXISTS (SELECT 1 FROM object_unit AS u WHERE u.state IN ('ready', 'running'))) AS t ON 1) AS q",
        &[],
    );
    let cap = cap.sql;
    assert!(cap.contains(") AS t ON TRUE) AS q"), "{}", cap);
    assert!(
        cap.contains("WHERE \"state\" IN ('ready', 'running')"),
        "{}",
        cap
    );
    let paths = work_sql(
        "SELECT count(*) FROM object_wave AS w JOIN json_each(coalesce(iif(:unit IS NULL, :write_paths, (SELECT iif(t.active, NULL, t.write_paths) FROM (SELECT 1 AS active, w.write_paths AS write_paths) AS t)), '[]')) AS x",
        &["unit", "write_paths"],
    );
    assert!(
        paths
            .sql
            .contains("CAST((SELECT CASE WHEN t.active THEN NULL ELSE t.write_paths END"),
        "{}",
        paths.sql
    );
    let amend = work_sql(
        "SELECT 1 FROM object_decision AS d WHERE d.kind IN ('departure', 'choice_where_silent') AND (json_extract(d.intent, '$.native_key') = :intent OR EXISTS (SELECT 1 FROM object_wave AS w WHERE w._key = json_extract(d.wave, '$.native_key') AND json_extract(w.intent, '$.native_key') = :intent)) ORDER BY d.at DESC LIMIT max(1, min(10, coalesce(:limit, 10)))",
        &["intent", "limit"],
    );
    assert!(!amend.sql.starts_with("WITH "), "{}", amend.sql);
    assert!(amend.sql.contains("LIMIT 1) IS NOT NULL)"), "{}", amend.sql);
    let all = repo_functions();
    let (_, schema, pg, sql, order) = all.iter().find(|f| f.0 == "sql_units_owing_use").unwrap();
    let (_, views) = translate_select_views(schema, pg, sql, order).unwrap();
    assert!(views.contains("object_intent"), "{views:?}");
}

// spec: specs/ont/store-pg.md#R17
// spec: specs/ont/store-pg.md#R19
#[test]
fn parity_v51_r2_counterexamples() {
    let ls = link_desk();

    // 1. Unqualified column in NOT EXISTS `<lhs>` must NOT be lifted out of the subquery.
    let rel_schema = Schema::parse(
        json!({
            "format": "ontology-schema/v1",
            "domain": "desk",
            "version": 1,
            "namespace": {"instance": "test", "account": "root"},
            "object_types": {
                "release": {
                    "owner": "ontology",
                    "primary_key": {"from": "$action_id"},
                    "properties": {
                        "replaces": {"type": "string", "required": false},
                        "status": {"type": "string", "required": false}
                    }
                }
            },
            "link_types": {}
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    let unqual_lhs = translate_select(
        &rel_schema,
        "ont_desk",
        "SELECT r._key FROM object_release AS r WHERE NOT EXISTS (SELECT 1 FROM object_release AS n WHERE n._key = replaces AND n.status = 'published')",
        &[],
    )
    .unwrap()
    .sql;
    assert!(unqual_lhs.contains("NOT EXISTS ("), "{unqual_lhs}");
    assert!(!unqual_lhs.contains("ANY(ARRAY("), "{unqual_lhs}");

    // 2. Top-level OR skips CTE indexed-filter pushdown.
    let cte_or = translate_select(
        &ls,
        "ont_desk",
        "SELECT (SELECT count(*) FROM object_item AS i WHERE i.state = 'open' OR i.title = 'x'), (SELECT count(*) FROM object_item AS j WHERE j.state = 'closed')",
        &[],
    )
    .unwrap()
    .sql;
    assert!(
        cte_or.starts_with("WITH \"_ont_cte_0\" AS MATERIALIZED (SELECT "),
        "{cte_or}"
    );
    let (cte_head, _) = cte_or.split_once(" SELECT ").unwrap();
    assert!(!cte_head.contains(" WHERE "), "{cte_head}");

    // 3. Two occurrences with different indexed filters merge as union.
    let cte_union = translate_select(
        &ls,
        "ont_desk",
        "SELECT (SELECT count(*) FROM object_item AS i WHERE i.state = 'open'), (SELECT count(*) FROM object_item AS j WHERE j.state = 'closed')",
        &[],
    )
    .unwrap()
    .sql;
    assert!(
        cte_union.starts_with(
            "WITH \"_ont_cte_0\" AS MATERIALIZED (SELECT \"state\" FROM \"ont_desk\".\"object_item\" WHERE \"state\" IN ('closed', 'open')) "
        ),
        "{cte_union}"
    );

    // 4. One occurrence without a filter skips CTE indexed-filter pushdown.
    let cte_unfiltered = translate_select(
        &ls,
        "ont_desk",
        "SELECT (SELECT count(*) FROM object_item AS i WHERE i.state = 'open'), (SELECT count(*) FROM object_item AS j)",
        &[],
    )
    .unwrap()
    .sql;
    assert!(
        cte_unfiltered.starts_with("WITH \"_ont_cte_0\" AS MATERIALIZED (SELECT "),
        "{cte_unfiltered}"
    );
    let (cte_head, _) = cte_unfiltered.split_once(" SELECT ").unwrap();
    assert!(!cte_head.contains(" WHERE "), "{cte_head}");

    // 5. `rest` referencing an outer alias leaves NOT EXISTS inline.
    let rest_outer = translate_select(
        &ls,
        "ont_desk",
        "SELECT r._key FROM object_item AS r WHERE NOT EXISTS (SELECT 1 FROM object_item AS n WHERE n._key = json_extract(r.parent, '$.native_key') AND n.state = r.state)",
        &[],
    )
    .unwrap()
    .sql;
    assert!(rest_outer.contains("NOT EXISTS ("), "{rest_outer}");
    assert!(!rest_outer.contains("ANY(ARRAY("), "{rest_outer}");

    // 6. BETWEEN 0 AND 1 stays numeric (neither 0 nor 1 rewritten to FALSE/TRUE).
    assert_eq!(
        ok("SELECT 1 FROM object_desk_task AS t WHERE t.due BETWEEN 0 AND 1"),
        format!("SELECT 1 FROM {T} AS t WHERE t.due BETWEEN 0 AND 1")
    );

    // 7. Uncorrelated expression subqueries pinned by json_extract(<alias>.<ref>, '$.native_key') = :param
    // stay inline to use idx_ont_<type>_<ref>_nk instead of hoisting full-table materialized CTEs.
    let stop_disp = work_sql(
        "SELECT (SELECT count(*) FROM object_run AS r WHERE json_extract(r.unit, '$.native_key') = :unit), (SELECT count(*) FROM object_review AS rv WHERE json_extract(rv.unit, '$.native_key') = :unit), (SELECT count(*) FROM object_run AS r WHERE json_extract(r.unit, '$.native_key') = :unit)",
        &["unit"],
    );
    assert!(
        !stop_disp.sql.starts_with("WITH "),
        "ref-nk pinned subqueries should not hoist: {}",
        stop_disp.sql
    );
    assert!(
        stop_disp.sql.contains("\"work\".\"object_run\""),
        "{}",
        stop_disp.sql
    );
    assert!(
        stop_disp.sql.contains("\"work\".\"object_review\""),
        "{}",
        stop_disp.sql
    );

    // 8. Negative cases for ref-nk pin detection: top-level OR and correlated subqueries
    // still hoist into a materialized CTE rather than staying inline.
    let ref_nk_or = translate_select(
        &ls,
        "ont_desk",
        "SELECT (SELECT count(*) FROM object_item AS i WHERE json_extract(i.parent, '$.native_key') = :u OR i.state = 'open'), (SELECT count(*) FROM object_item AS j WHERE json_extract(j.parent, '$.native_key') = :u OR j.state = 'closed')",
        &["u".to_string()],
    )
    .unwrap()
    .sql;
    assert!(
        ref_nk_or.starts_with("WITH \"_ont_cte_0\" AS MATERIALIZED (SELECT "),
        "top-level OR should still hoist: {ref_nk_or}"
    );
    let ref_nk_corr = translate_select(
        &ls,
        "ont_desk",
        "SELECT o._key, (SELECT count(*) FROM object_item AS i WHERE json_extract(i.parent, '$.native_key') = :u AND i.state = o.state) FROM object_item AS o",
        &["u".to_string()],
    )
    .unwrap()
    .sql;
    assert!(
        ref_nk_corr.starts_with("WITH \"_ont_cte_0\" AS MATERIALIZED (SELECT "),
        "correlated ref-nk subquery should still hoist: {ref_nk_corr}"
    );
}
