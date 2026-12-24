//! Structural zero-PII isolation tests (`specs/ont/store-pg.md` R48):
//! - `Schema.pii_classification` serde, defaults, and `deny_unknown_fields`
//! - `install_ddl` / `install_ddl_with_mode` policy + W10C-F11 `kcpalantir_ro`
//! - `PgConn::connect_checked` pre-socket & post-connect checks, `SET search_path = ''`,
//!   `SELECT current_database()`, `StoreDomains` empty-slice refusal, `assert_schema_allowed`
//! - `PgStore` refusal of `Restricted` on first-install and `None -> Restricted` upgrade
//! - Two-tier `sync::reader_check_schema` preserving R14 (`kcpalantir_ro` never queries
//!   `schema_installs` on connect and keeps SQLSTATE `42501`)
//! - External-consumer compile-fail verification under default features (zero `test-wire`)
#![allow(clippy::unwrap_used, clippy::expect_used)]

use ont_core::schema::{PiiClassification, Schema};
use ont_pg::ddl::{DdlMode, install_ddl, install_ddl_with_mode};
use ont_pg::store::sha256_hex;
use ont_pg::sync::{copy_domain, export_domain, reader_check_schema, reconcile_pg};
use ont_pg::wire::{OID_TEXT, PgConn, PgConnectionScope};
use ont_pg::{
    Password, PgConfig, PgDomain, PgStore, PgStoreConfig, ReconcileOptions,
    check_pg_connection_policy, private_database, probe_engine_indexes,
    reconcile_engine_indexes_on_conn,
};
use ont_sql::{Install, StoreBackend};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const PASSWORD: &str = "s3cret-Synthetic-PW";

fn temp_dir(tag: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "ont-pg-iso-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn schema_bytes(domain: &str, version: u64, pii: Option<&str>) -> Vec<u8> {
    let mut v = json!({
        "format": "ontology-schema/v1",
        "domain": domain,
        "version": version,
        "namespace": {"instance": "test", "account": "root"},
        "object_types": {
            format!("{domain}_item"): {
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "properties": {
                    "title": {"type": "string", "required": true}
                }
            }
        }
    });
    if let Some(cls) = pii {
        v["pii_classification"] = json!(cls);
    }
    serde_json::to_vec(&v).unwrap()
}

fn read_msg(s: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    s.read_exact(&mut head).ok()?;
    let len = i32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize - 4;
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).ok()?;
    Some((head[0], body))
}

fn send(s: &mut TcpStream, tag: u8, body: &[u8]) {
    let mut out = vec![tag];
    out.extend_from_slice(&(body.len() as i32 + 4).to_be_bytes());
    out.extend_from_slice(body);
    let _ = s.write_all(&out);
}

fn cstr(b: &[u8], at: &mut usize) -> String {
    let end = *at + b[*at..].iter().position(|x| *x == 0).unwrap();
    let text = String::from_utf8(b[*at..end].to_vec()).unwrap();
    *at = end + 1;
    text
}

#[derive(Clone)]
enum Reply {
    Rows(Vec<(&'static str, u32)>, Vec<Vec<Option<String>>>),
    Error(&'static str),
    Done(&'static str),
}

fn write_reply(s: &mut TcpStream, reply: &Reply) {
    match reply {
        Reply::Rows(cols, data) => {
            let mut desc = (cols.len() as i16).to_be_bytes().to_vec();
            for (name, oid) in cols {
                desc.extend_from_slice(name.as_bytes());
                desc.push(0);
                desc.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
                desc.extend_from_slice(&oid.to_be_bytes());
                desc.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
            }
            send(s, b'T', &desc);
            for row in data {
                let mut body = (row.len() as i16).to_be_bytes().to_vec();
                for c in row {
                    match c {
                        None => body.extend_from_slice(&(-1i32).to_be_bytes()),
                        Some(v) => {
                            body.extend_from_slice(&(v.len() as i32).to_be_bytes());
                            body.extend_from_slice(v.as_bytes());
                        }
                    }
                }
                send(s, b'D', &body);
            }
            send(s, b'C', format!("SELECT {}\0", data.len()).as_bytes());
        }
        Reply::Error(code) => send(
            s,
            b'E',
            format!("SERROR\0C{code}\0Msynthetic {code}\0\0").as_bytes(),
        ),
        Reply::Done(tag) => send(s, b'C', format!("{tag}\0").as_bytes()),
    }
}

struct MockPg {
    port: u16,
    connections: Arc<Mutex<usize>>,
    sqls: Arc<Mutex<Vec<String>>>,
}

impl MockPg {
    fn new(
        reported_db: Option<&'static str>,
        handler: impl Fn(&str) -> Reply + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(Mutex::new(0usize));
        let sqls = Arc::new(Mutex::new(Vec::new()));
        let handler = Arc::new(handler);
        let (c_ref, s_ref) = (Arc::clone(&connections), Arc::clone(&sqls));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { return };
                let (c_ref, s_ref, handler) =
                    (Arc::clone(&c_ref), Arc::clone(&s_ref), Arc::clone(&handler));
                std::thread::spawn(move || {
                    *c_ref.lock().unwrap() += 1;
                    let mut len = [0u8; 4];
                    if s.read_exact(&mut len).is_err() {
                        return;
                    }
                    let mut startup = vec![0u8; i32::from_be_bytes(len) as usize - 4];
                    if s.read_exact(&mut startup).is_err() {
                        return;
                    }
                    let mut startup_db = "corpus".to_string();
                    let mut sat = 4;
                    while sat < startup.len() && startup[sat] != 0 {
                        let k = cstr(&startup, &mut sat);
                        let v = cstr(&startup, &mut sat);
                        if k == "database" {
                            startup_db = v;
                        }
                    }
                    let db_name = reported_db.unwrap_or(&startup_db).to_string();
                    send(&mut s, b'R', &0i32.to_be_bytes());
                    send(&mut s, b'S', b"server_version\x0017.2\x00");
                    send(&mut s, b'Z', b"I");
                    let mut cur_sql = String::new();
                    while let Some((tag, body)) = read_msg(&mut s) {
                        let mut at = 0;
                        match tag {
                            b'Q' => {
                                let text = cstr(&body, &mut at);
                                s_ref.lock().unwrap().push(text.clone());
                                let reply = if text == "SET search_path = ''" {
                                    Reply::Done("SET")
                                } else {
                                    handler(&text)
                                };
                                write_reply(&mut s, &reply);
                                send(&mut s, b'Z', b"I");
                            }
                            b'P' => {
                                cstr(&body, &mut at);
                                cur_sql = cstr(&body, &mut at);
                            }
                            b'S' => {
                                s_ref.lock().unwrap().push(cur_sql.clone());
                                send(&mut s, b'1', &[]);
                                send(&mut s, b'2', &[]);
                                let reply = if cur_sql == "SELECT current_database()" {
                                    Reply::Rows(
                                        vec![("current_database", OID_TEXT)],
                                        vec![vec![Some(db_name.clone())]],
                                    )
                                } else {
                                    handler(&cur_sql)
                                };
                                write_reply(&mut s, &reply);
                                send(&mut s, b'Z', b"I");
                            }
                            b'X' => return,
                            _ => {}
                        }
                    }
                });
            }
        });
        Self {
            port,
            connections,
            sqls,
        }
    }

    fn wire(&self, user: &str, database: &str) -> PgConfig {
        let mut c = PgConfig::new("127.0.0.1", self.port, user, database);
        c.password = Some(Password::new(PASSWORD));
        c
    }

    fn connections(&self) -> usize {
        *self.connections.lock().unwrap()
    }

    fn sqls(&self) -> Vec<String> {
        self.sqls.lock().unwrap().clone()
    }

    fn clear(&self) {
        self.sqls.lock().unwrap().clear();
    }
}

// spec: specs/ont/store-pg.md#R48
#[test]
fn pii_classification_schema_serde_defaults_and_deny_unknown_fields() {
    let work = Schema::parse(&schema_bytes("work", 1, None)).unwrap();
    assert_eq!(work.pii_classification, None);
    assert_eq!(
        work.effective_pii_classification(),
        Some(PiiClassification::None)
    );
    assert!(work.is_zero_pii());

    let corpus = Schema::parse(&schema_bytes("corpus", 1, None)).unwrap();
    assert_eq!(corpus.pii_classification, None);
    assert!(corpus.is_zero_pii());

    let work_restricted = Schema::parse(&schema_bytes("work", 2, Some("restricted"))).unwrap();
    assert_eq!(
        work_restricted.pii_classification,
        Some(PiiClassification::Restricted)
    );
    assert_eq!(
        work_restricted.effective_pii_classification(),
        Some(PiiClassification::Restricted)
    );
    assert!(!work_restricted.is_zero_pii());

    let other_omitted = Schema::parse(&schema_bytes("desk", 1, None)).unwrap();
    assert_eq!(other_omitted.effective_pii_classification(), None);
    assert!(!other_omitted.is_zero_pii());

    let other_none = Schema::parse(&schema_bytes("desk", 1, Some("none"))).unwrap();
    assert_eq!(
        other_none.effective_pii_classification(),
        Some(PiiClassification::None)
    );
    assert!(other_none.is_zero_pii());

    // Invalid classification value or unknown runtime override field fails deny_unknown_fields.
    assert!(Schema::parse(&schema_bytes("desk", 1, Some("public"))).is_err());
    let mut bad: Value = serde_json::from_slice(&schema_bytes("work", 1, Some("none"))).unwrap();
    bad["allows_pii"] = json!(true);
    assert!(Schema::parse(&serde_json::to_vec(&bad).unwrap()).is_err());
}

// spec: specs/ont/store-pg.md#R48
// spec: specs/ont/store-pg.md#R14
#[test]
fn install_ddl_enforces_zero_pii_policy_and_kcpalantir_ro_guard() {
    let work = Schema::parse(&schema_bytes("work", 1, None)).unwrap();
    let work_restricted = Schema::parse(&schema_bytes("work", 2, Some("restricted"))).unwrap();
    let desk_omitted = Schema::parse(&schema_bytes("desk", 1, None)).unwrap();
    let desk_none = Schema::parse(&schema_bytes("desk", 1, Some("none"))).unwrap();
    let academy_none = Schema::parse(&schema_bytes("academy_memory", 1, Some("none"))).unwrap();

    assert!(install_ddl(&work, "corpus", "work", None).is_ok());
    assert!(install_ddl(&desk_none, "corpus", "desk", None).is_ok());
    assert!(install_ddl(&desk_omitted, "scratch", "desk", None).is_ok());

    // Non-legacy domain without explicit "none" is refused on corpus.
    assert_eq!(
        install_ddl(&desk_omitted, "corpus", "desk", None)
            .unwrap_err()
            .code,
        "store_failure"
    );
    // Restricted is refused on both corpus and scratch.
    for db in ["corpus", "scratch"] {
        assert_eq!(
            install_ddl(&work_restricted, db, "work", None)
                .unwrap_err()
                .code,
            "store_failure"
        );
    }
    // academy* domain or pg_schema is refused on corpus even with pii_classification = "none".
    assert_eq!(
        install_ddl(&academy_none, "corpus", "academy_memory", None)
            .unwrap_err()
            .code,
        "store_failure"
    );
    assert_eq!(
        install_ddl(&work, "corpus", "academy_pg", None)
            .unwrap_err()
            .code,
        "store_failure"
    );
    // W10C-F11 kcpalantir_ro guard remains enforced on work.
    assert_eq!(
        install_ddl_with_mode(
            &work,
            "corpus",
            "work",
            Some("kcpalantir_ro"),
            DdlMode::Legacy,
        )
        .unwrap_err()
        .code,
        "store_failure"
    );
}

// spec: specs/ont/store-pg.md#R48
#[test]
fn connect_checked_enforces_pre_socket_post_connect_search_path_and_allowed_schemas() {
    let mock = MockPg::new(None, |_| Reply::Done("OK"));

    // 1. Empty StoreDomains is refused pre-socket.
    assert_eq!(
        PgConn::connect_checked(
            &mock.wire("ont_engine", "corpus"),
            PgConnectionScope::StoreDomains { domains: &[] }
        )
        .unwrap_err()
        .code,
        "store_failure"
    );

    // 2. academy* in StoreDomains or Domain on corpus is refused pre-socket.
    let bad_domains = [PgDomain {
        name: "academy_memory".into(),
        pg_schema: "academy_memory".into(),
        reader_role: None,
    }];
    assert_eq!(
        PgConn::connect_checked(
            &mock.wire("ont_engine", "corpus"),
            PgConnectionScope::StoreDomains {
                domains: &bad_domains,
            },
        )
        .unwrap_err()
        .code,
        "store_failure"
    );
    assert_eq!(
        PgConn::connect_checked(
            &mock.wire("ont_engine", "corpus"),
            PgConnectionScope::Domain {
                domain: "work",
                pg_schema: "academy_shadow",
                schema: None,
            },
        )
        .unwrap_err()
        .code,
        "store_failure"
    );
    assert_eq!(mock.connections(), 0);

    // 3. Valid connect_checked sends SET search_path = '' and SELECT current_database() first.
    let mut conn = PgConn::connect_checked(
        &mock.wire("ont_engine", "corpus"),
        PgConnectionScope::Domain {
            domain: "work",
            pg_schema: "work",
            schema: None,
        },
    )
    .unwrap();
    assert_eq!(conn.database(), "corpus");
    assert!(conn.allowed_schemas().contains("work"));
    assert_eq!(
        mock.sqls(),
        ["SET search_path = ''", "SELECT current_database()"]
    );
    assert!(conn.assert_schema_allowed("work").is_ok());
    assert_eq!(
        conn.assert_schema_allowed("corpus").unwrap_err().code,
        "store_failure"
    );
    assert_eq!(
        conn.assert_schema_allowed("public").unwrap_err().code,
        "store_failure"
    );

    // 4. Cross-schema access through sync / engine_indexes fails before sending SQL.
    mock.clear();
    let lite = ont_sql::rusqlite::Connection::open_in_memory().unwrap();
    let corpus_schema = Schema::parse(&schema_bytes("corpus", 1, None)).unwrap();
    assert_eq!(
        copy_domain(&mut conn, &lite, &corpus_schema, "corpus", None)
            .unwrap_err()
            .code,
        "store_failure"
    );
    assert_eq!(
        reconcile_pg(&mut conn, "corpus").unwrap_err().code,
        "store_failure"
    );
    let mut lite_mut = ont_sql::rusqlite::Connection::open_in_memory().unwrap();
    assert_eq!(
        export_domain(&mut conn, "corpus", &mut lite_mut)
            .unwrap_err()
            .code,
        "store_failure"
    );
    assert_eq!(
        probe_engine_indexes(&mut conn, "corpus").unwrap_err().code,
        "store_failure"
    );
    assert_eq!(
        reconcile_engine_indexes_on_conn(&mut conn, "corpus", ReconcileOptions::default())
            .unwrap_err()
            .code,
        "store_failure"
    );
    assert!(mock.sqls().is_empty(), "{:?}", mock.sqls());

    // 5. Post-connect enforcement: even if the client config names the private
    //    database, if the server reports current_database() == "corpus", academy*
    //    is refused!
    let redirect_mock = MockPg::new(Some("corpus"), |_| Reply::Done("OK"));
    assert_eq!(
        PgConn::connect_checked(
            &redirect_mock.wire("academy_engine", "academy"),
            PgConnectionScope::Domain {
                domain: "academy_memory",
                pg_schema: "academy_memory",
                schema: None,
            },
        )
        .unwrap_err()
        .code,
        "store_failure"
    );
    assert_eq!(redirect_mock.connections(), 1);
    assert_eq!(
        redirect_mock.sqls(),
        ["SET search_path = ''", "SELECT current_database()"]
    );
}

// spec: specs/ont/store-pg.md#R48
#[test]
fn store_refuses_restricted_on_first_install_and_upgrade_none_to_restricted() {
    let v1_bytes = schema_bytes("work", 1, None);
    let v1_sha = sha256_hex(&v1_bytes);
    let v1_hex = format!(
        "\\x{}",
        v1_bytes
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let v2_restricted = schema_bytes("work", 2, Some("restricted"));

    // Case A: First install of Restricted on empty work schema -> refused before any DDL.
    let empty_mock = MockPg::new(None, |sql| {
        if sql.contains("schema_installs ORDER BY version DESC") {
            Reply::Error("42P01")
        } else {
            Reply::Done("OK")
        }
    });
    let cfg = PgStoreConfig::with_domains(
        empty_mock.wire("ont_engine", "corpus"),
        vec![PgDomain {
            name: "work".into(),
            pg_schema: "work".into(),
            reader_role: None,
        }],
    )
    .unwrap();
    let mut store = PgStore::open(cfg).unwrap();
    empty_mock.clear();
    assert_eq!(
        store
            .install_schema(&v2_restricted, &Install::default())
            .unwrap_err()
            .code,
        "store_failure"
    );
    assert_eq!(
        store.plan_schema(&v2_restricted).unwrap_err().code,
        "store_failure"
    );
    assert_eq!(
        store
            .install_planned(&v2_restricted, &Install::default())
            .unwrap_err()
            .code,
        "store_failure"
    );
    assert!(empty_mock.sqls().is_empty(), "{:?}", empty_mock.sqls());

    // Case B: Upgrade None -> Restricted on already-installed work v1 -> refused before DDL.
    let v1_sha_clone = v1_sha.clone();
    let v1_hex_clone = v1_hex.clone();
    let installed_mock = MockPg::new(None, move |sql| {
        if sql.contains("schema_installs ORDER BY version DESC") {
            let bytes = if sql.contains("SELECT version, sha256, bytes") {
                Some(v1_hex_clone.clone())
            } else {
                None
            };
            Reply::Rows(
                vec![("version", 20), ("sha256", 25), ("bytes", 17)],
                vec![vec![Some("1".into()), Some(v1_sha_clone.clone()), bytes]],
            )
        } else {
            Reply::Done("OK")
        }
    });
    let cfg2 = PgStoreConfig::with_domains(
        installed_mock.wire("ont_engine", "corpus"),
        vec![PgDomain {
            name: "work".into(),
            pg_schema: "work".into(),
            reader_role: None,
        }],
    )
    .unwrap();
    let mut store2 = PgStore::open(cfg2).unwrap();
    assert_eq!(store2.domains(), ["work"]);
    installed_mock.clear();
    assert_eq!(
        store2
            .install_schema(&v2_restricted, &Install::default())
            .unwrap_err()
            .code,
        "store_failure"
    );
    assert_eq!(
        store2.plan_schema(&v2_restricted).unwrap_err().code,
        "store_failure"
    );
    assert_eq!(
        store2
            .install_planned(&v2_restricted, &Install::default())
            .unwrap_err()
            .code,
        "store_failure"
    );
    assert!(
        installed_mock.sqls().is_empty(),
        "{:?}",
        installed_mock.sqls()
    );
}

// spec: specs/ont/store-pg.md#R14
// spec: specs/ont/store-pg.md#R48
#[test]
fn two_tier_reader_check_schema_preserves_r14_kcpalantir_ro_42501() {
    let mock = MockPg::new(None, |sql| {
        if sql.contains("\"object_publication\"") {
            Reply::Rows(vec![("count", 20)], vec![vec![Some("42".into())]])
        } else {
            Reply::Error("42501")
        }
    });
    let corpus_schema = Schema::parse(&schema_bytes("corpus", 1, None)).unwrap();

    // kcpalantir_ro never queries schema_installs on connect; explicit denied check sees 42501.
    let (res, ok) = reader_check_schema(
        &mock.wire("kcpalantir_ro", "corpus"),
        "corpus",
        "corpus",
        Some(&corpus_schema),
        "object_publication",
        &["schema_installs", "heads", "history", "action_log"],
    );
    assert!(ok, "{res}");
    assert_eq!(res["role"], "kcpalantir_ro");
    assert_eq!(res["object_publication"], "ok");
    assert_eq!(res["schema_installs"], "42501");
    assert_eq!(res["heads"], "42501");
    assert_eq!(res["history"], "42501");
    assert_eq!(res["action_log"], "42501");
    let sqls = mock.sqls();
    assert_eq!(sqls[0], "SET search_path = ''");
    assert_eq!(sqls[1], "SELECT current_database()");
    assert!(sqls[2].contains("\"corpus\".\"object_publication\""));
    // Without schema_installs in denied_tables, schema_installs is NEVER queried at all.
    mock.clear();
    let (_, ok2) = reader_check_schema(
        &mock.wire("kcpalantir_ro", "corpus"),
        "corpus",
        "corpus",
        None,
        "object_publication",
        &["heads", "history", "action_log"],
    );
    assert!(ok2);
    assert!(
        mock.sqls().iter().all(|s| !s.contains("schema_installs")),
        "{:?}",
        mock.sqls()
    );

    // academy* on corpus is blocked pre-socket (0 new connections).
    let before = mock.connections();
    let (bad, bad_ok) = reader_check_schema(
        &mock.wire("kcpalantir_ro", "corpus"),
        "academy_memory",
        "academy_memory",
        None,
        "object_student",
        &["heads"],
    );
    assert!(!bad_ok, "{bad}");
    assert_eq!(mock.connections(), before);
}

// spec: specs/ont/store-pg.md#R49
#[test]
fn only_the_private_database_takes_a_restricted_schema_or_a_private_domain() {
    let private = private_database().expect("private-database.json has its form");
    let home = private.database.as_str();
    let domain = format!("{}_memory", private.domain_prefix);
    let restricted = Schema::parse(&schema_bytes(&domain, 1, Some("restricted"))).unwrap();
    let unmarked = Schema::parse(&schema_bytes(&domain, 1, None)).unwrap();
    let desk_restricted = Schema::parse(&schema_bytes("desk", 1, Some("restricted"))).unwrap();
    let desk = Schema::parse(&schema_bytes("desk", 1, Some("none"))).unwrap();

    // Accepted at home, with the mark and before the schema carries it.
    for schema in [&restricted, &unmarked] {
        assert!(check_pg_connection_policy(home, &domain, &domain, Some(schema)).is_ok());
        assert!(install_ddl(schema, home, &domain, None).is_ok());
    }
    // Refused everywhere else: also in a scratch database, in another spelling of the
    // name (another database to PostgreSQL) and in a name that only begins like it.
    let upper = home.to_uppercase();
    let longer = format!("{home}_two");
    for database in ["corpus", "postgres", "rehearse_copy", &upper, &longer] {
        for schema in [&restricted, &unmarked] {
            assert_eq!(
                install_ddl(schema, database, &domain, None)
                    .unwrap_err()
                    .code,
                "store_failure",
                "{database}"
            );
        }
        // The name alone refuses, before a schema is known (a marker, a connection).
        for (name, pg_schema) in [
            (domain.as_str(), "plain"),
            ("plain", domain.as_str()),
            ("ACADEMY", "plain"),
        ] {
            assert!(
                check_pg_connection_policy(database, name, pg_schema, None).is_err(),
                "{database} {name} {pg_schema}"
            );
        }
        // The mark alone refuses, whatever the domain is called.
        assert!(
            check_pg_connection_policy(database, "desk", "desk", Some(&desk_restricted)).is_err(),
            "{database}"
        );
    }
    // The other way round: no other domain enters the private database.
    for (name, pg_schema) in [
        ("work", "work"),
        ("work", domain.as_str()),
        (domain.as_str(), "work"),
    ] {
        assert!(check_pg_connection_policy(home, name, pg_schema, None).is_err());
    }
    assert!(check_pg_connection_policy(home, &domain, &domain, Some(&desk)).is_err());
}

// spec: specs/ont/store-pg.md#R49
#[test]
fn a_store_that_already_holds_a_restricted_schema_opens_in_the_private_database_only() {
    // A dump restored elsewhere, or a row written past the engine: the schema is
    // there already, so the install gate is passed and the open has to refuse, and
    // with it every read and every action.
    let answer = |domain: &str| {
        let bytes = schema_bytes(domain, 1, Some("restricted"));
        let sha = sha256_hex(&bytes);
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        move |sql: &str| {
            if sql.contains("schema_installs ORDER BY version DESC") {
                Reply::Rows(
                    vec![("version", 20), ("sha256", 25), ("bytes", 17)],
                    vec![vec![
                        Some("1".into()),
                        Some(sha.clone()),
                        Some(format!("\\x{hex}")),
                    ]],
                )
            } else {
                Reply::Done("OK")
            }
        }
    };
    let config = |mock: &MockPg, database: &str, domain: &str| {
        PgStoreConfig::with_domains(
            mock.wire("ont_engine", database),
            vec![PgDomain {
                name: domain.into(),
                pg_schema: domain.into(),
                reader_role: None,
            }],
        )
    };
    let private = private_database().unwrap();
    let memory = format!("{}_memory", private.domain_prefix);

    let home = MockPg::new(None, answer(&memory));
    let store = PgStore::open(config(&home, &private.database, &memory).unwrap()).unwrap();
    assert_eq!(store.domains(), [memory.as_str()]);

    // A private name is refused before any connection, another one once its schema is read.
    let away = MockPg::new(None, answer(&memory));
    assert_eq!(
        config(&away, "rehearse_copy", &memory).unwrap_err().code,
        "store_failure"
    );
    assert_eq!(away.connections(), 0);
    let desk = MockPg::new(None, answer("desk"));
    for database in ["corpus", "rehearse_copy"] {
        assert_eq!(
            PgStore::open(config(&desk, database, "desk").unwrap())
                .unwrap_err()
                .code,
            "store_failure",
            "{database}"
        );
    }

    // The server's own word on its database decides, not the client's.
    let lying = MockPg::new(Some("corpus"), answer(&memory));
    assert_eq!(
        PgStore::open(config(&lying, &private.database, &memory).unwrap())
            .unwrap_err()
            .code,
        "store_failure"
    );
}

fn collect_deps_dirs(exe: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(parent) = exe.parent() {
        dirs.push(parent.to_path_buf());
    }
    // Support both classic `<profile>/deps` and Cargo's `<profile>/build/<pkg>/<hash>/out` layout.
    let mut cur = exe.parent();
    while let Some(p) = cur {
        if p.file_name().and_then(|n| n.to_str()) == Some("build") {
            if let Ok(pkgs) = std::fs::read_dir(p) {
                for pkg in pkgs.flatten() {
                    let Ok(hashes) = std::fs::read_dir(pkg.path()) else {
                        continue;
                    };
                    for hash in hashes.flatten() {
                        let out = hash.path().join("out");
                        if out.is_dir() {
                            dirs.push(out);
                        }
                    }
                }
            }
            break;
        }
        let sibling_deps = p.join("deps");
        if sibling_deps.is_dir() && !dirs.contains(&sibling_deps) {
            dirs.push(sibling_deps);
        }
        cur = p.parent();
    }
    dirs
}

fn find_latest_dep(deps_dirs: &[PathBuf], crate_name: &str) -> PathBuf {
    let prefix = format!("lib{crate_name}-");
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for dir in deps_dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.starts_with(&prefix) || !name.ends_with(".rlib") {
                continue;
            }
            let mtime = path
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
                best = Some((mtime, path));
            }
        }
    }
    best.map(|(_, p)| p)
        .unwrap_or_else(|| panic!("missing {prefix}*.rlib in {deps_dirs:?}"))
}

// spec: specs/ont/store-pg.md#R48
#[test]
fn compile_fail_external_consumer_default_features() {
    let exe = std::env::current_exe().unwrap();
    let deps_dirs = collect_deps_dirs(&exe);
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let lib_rs = manifest_dir.join("src/lib.rs");
    let tmp = temp_dir("compile-fail");

    // Compile ont-pg library with DEFAULT features (NO --cfg feature="test-wire").
    let ont_pg_rmeta = tmp.join("libont_pg.rmeta");
    let mut build = Command::new("rustc");
    build
        .args([
            "--crate-name",
            "ont_pg",
            "--crate-type",
            "lib",
            "--edition",
            "2024",
            "--emit=metadata",
        ])
        .arg("--out-dir")
        .arg(&tmp);
    for dir in &deps_dirs {
        build.arg("-L").arg(format!("dependency={}", dir.display()));
    }
    for dep in ["ont_core", "ont_sql", "rustix", "serde_json", "sha2"] {
        let p = find_latest_dep(&deps_dirs, dep);
        build.arg("--extern").arg(format!("{dep}={}", p.display()));
    }
    build.arg(&lib_rs);
    let build_out = build.output().unwrap();
    assert!(
        build_out.status.success(),
        "default-feature build of ont-pg failed:\n{}",
        String::from_utf8_lossy(&build_out.stderr)
    );
    assert!(ont_pg_rmeta.exists());

    let check_snippet = |name: &str, code: &str| -> (bool, String) {
        let src = tmp.join(format!("{name}.rs"));
        let out_file = tmp.join(format!("lib{name}.rmeta"));
        std::fs::write(&src, code).unwrap();
        let mut cmd = Command::new("rustc");
        cmd.args([
            "--crate-name",
            name,
            "--crate-type",
            "lib",
            "--edition",
            "2024",
            "--emit=metadata",
        ]);
        for dir in &deps_dirs {
            cmd.arg("-L").arg(format!("dependency={}", dir.display()));
        }
        let output = cmd
            .arg("--extern")
            .arg(format!("ont_pg={}", ont_pg_rmeta.display()))
            .arg("-o")
            .arg(&out_file)
            .arg(&src)
            .output()
            .unwrap();
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stderr).to_string(),
        )
    };

    // Positive control: public default-feature API compiles cleanly.
    let (ok, err) = check_snippet(
        "positive_control",
        "use ont_pg::{PgConfig, PgDomain, PgStore, PgStoreConfig, check_pg_connection_policy, install_ddl};
         pub fn check(c: PgConfig) {
             let _ = check_pg_connection_policy(&c.database, \"work\", \"work\", None);
             let _ = PgStoreConfig::new(c);
             let _ = (PgStore::open, install_ddl);
             let _ = PgDomain { name: \"work\".into(), pg_schema: \"work\".into(), reader_role: None };
         }",
    );
    assert!(ok, "positive control failed to compile:\n{err}");

    // Negative compile-fail assertions: wire, PgConn, connect, connect_for_test,
    // connect_checked, and all 8 raw SQL methods MUST fail to compile under default features.
    let cases: [(&str, &str); 14] = [
        ("wire_mod", "pub use ont_pg::wire;"),
        ("pg_conn_reexport", "pub use ont_pg::PgConn;"),
        (
            "connect",
            "pub fn f(c: &ont_pg::PgConfig) { let _ = ont_pg::PgConn::connect(c); }",
        ),
        (
            "connect_for_test",
            "pub fn f(c: &ont_pg::PgConfig) { let _ = ont_pg::PgConn::connect_for_test(c); }",
        ),
        (
            "connect_checked",
            "pub fn f(c: &ont_pg::PgConfig) { let _ = ont_pg::wire::PgConn::connect_checked(c, todo!()); }",
        ),
        (
            "simple_query",
            "pub fn f(c: &mut ont_pg::wire::PgConn) { let _ = c.simple_query(\"SELECT 1\"); }",
        ),
        (
            "batch_execute",
            "pub fn f(c: &mut ont_pg::wire::PgConn) { let _ = c.batch_execute(\"SELECT 1\"); }",
        ),
        (
            "query",
            "pub fn f(c: &mut ont_pg::wire::PgConn) { let _ = c.query(\"SELECT 1\", &[]); }",
        ),
        (
            "query_bounded",
            "pub fn f(c: &mut ont_pg::wire::PgConn) { let _ = c.query_bounded(\"SELECT 1\", &[], 1); }",
        ),
        (
            "query_prepared",
            "pub fn f(c: &mut ont_pg::wire::PgConn) { let _ = c.query_prepared(\"SELECT 1\", &[]); }",
        ),
        (
            "query_bounded_prepared",
            "pub fn f(c: &mut ont_pg::wire::PgConn) { let _ = c.query_bounded_prepared(\"SELECT 1\", &[], 1); }",
        ),
        (
            "query_raw_formats",
            "pub fn f(c: &mut ont_pg::wire::PgConn) { let _ = c.query_raw_formats(\"SELECT 1\", &[], &[]); }",
        ),
        (
            "execute",
            "pub fn f(c: &mut ont_pg::wire::PgConn) { let _ = c.execute(\"SELECT 1\", &[]); }",
        ),
        (
            "sync_copy_domain",
            "pub fn f() { let _ = ont_pg::sync::copy_domain; }",
        ),
    ];
    for (name, snippet) in cases {
        let (compiled, stderr) = check_snippet(name, snippet);
        assert!(
            !compiled,
            "external consumer case `{name}` unexpectedly compiled under default features"
        );
        assert!(
            !stderr.is_empty(),
            "expected compiler diagnostic for `{name}`"
        );
    }

    let _ = std::fs::remove_dir_all(&tmp);
    let _ = check_pg_connection_policy("corpus", "work", "work", None);
}
