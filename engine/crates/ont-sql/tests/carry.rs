#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Carrying a domain into a new file (`specs/ont/store-sql.md` R22 to R25):
//! synthetic schemas of the made-up domains `alpha` and `beta`, temporary
//! directories only.
use ont_core::schema::Schema;
use ont_core::{Change, Coverage, Knowledge, Lineage, Namespace, Observation, Scope};
use ont_sql::rusqlite::Connection;
use ont_sql::{
    ActionRow, CarriedAction, CarriedEdit, CarriedInstall, Carry, Edit, Install, Refusal, Store,
    fold,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ont-sql-carry-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .unwrap()
}
/// `alpha` version 1 from its fixture.
fn alpha_v1() -> Vec<u8> {
    fixture("alpha.schema.json")
}
/// `alpha` version 2: `item.count` retired, `shelf.label` an integer.
fn alpha_v2() -> Vec<u8> {
    let mut s: Value = serde_json::from_slice(&alpha_v1()).unwrap();
    s["version"] = json!(2);
    s["object_types"]["item"]["properties"]
        .as_object_mut()
        .unwrap()
        .remove("count");
    s["object_types"]["shelf"]["properties"]["label"]["type"] = json!("integer");
    serde_json::to_vec(&s).unwrap()
}
/// `alpha` version 3: version 2 without the type `tag`.
fn alpha_v3() -> Vec<u8> {
    let mut s: Value = serde_json::from_slice(&alpha_v2()).unwrap();
    s["version"] = json!(3);
    s["object_types"].as_object_mut().unwrap().remove("tag");
    serde_json::to_vec(&s).unwrap()
}
fn sha(bytes: &[u8]) -> String {
    Schema::check_installed_bytes(bytes, &BTreeSet::new())
        .unwrap()
        .pin()
        .sha256
        .clone()
}
fn carried(version: u64, bytes: Vec<u8>) -> CarriedInstall {
    CarriedInstall {
        version,
        sha256: sha(&bytes),
        bytes,
        install: Install {
            installed_at: version * 100,
            ..Install::default()
        },
    }
}
fn namespace() -> Namespace {
    Namespace {
        instance: "test".into(),
        account: "alpha".into(),
    }
}
fn scope() -> Scope {
    Scope::Domain {
        namespace: namespace(),
        domain: "alpha".into(),
        keys: BTreeMap::from([("team".to_string(), "red".to_string())]),
    }
}
fn fields(items: &[(&str, Value)]) -> BTreeMap<String, Knowledge> {
    items
        .iter()
        .map(|(k, v)| (k.to_string(), Knowledge::Value(v.clone())))
        .collect()
}
fn obs(
    revision: &str,
    change: Change,
    supersedes: Option<&str>,
    fields: BTreeMap<String, Knowledge>,
) -> Observation {
    Observation {
        revision: revision.into(),
        source_revision: format!("src-{revision}"),
        observed_at: 10,
        fresh_until: 20,
        change,
        supersedes: supersedes.map(str::to_string),
        coverage: Coverage::Partial,
        fields,
        lineage: Lineage {
            artifact_sha256: "0".repeat(64),
            pointer: format!("/{revision}"),
        },
    }
}
fn edit(
    object_type: &str,
    key: &str,
    observation: Observation,
    ingested_at: u64,
    version: u64,
) -> CarriedEdit {
    CarriedEdit {
        edit: Edit {
            object_type: object_type.into(),
            key: key.into(),
            scope: scope(),
            observation,
            ingested_at,
        },
        schema_version: version,
    }
}
fn item_id(key: &str) -> Value {
    json!({"object_type":"item","namespace":{"instance":"test","account":"alpha"},"native_key":key})
}
fn action(seq: u64, action_id: &str, edits: Value) -> CarriedAction {
    CarriedAction {
        seq,
        action_id: action_id.into(),
        action_type: "add_item".into(),
        schema_version: 1,
        actor: json!({"principal":"uid:0"}),
        submitted_at: 50,
        parameters: json!({"name":"x"}),
        basis: json!([]),
        edits,
    }
}
fn reader(dir: &Path) -> Connection {
    Store::open(dir).unwrap().reader("alpha").unwrap()
}
fn strings(c: &Connection, sql: &str) -> Vec<String> {
    let mut stmt = c.prepare(sql).unwrap();
    stmt.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}
fn ints(c: &Connection, sql: &str) -> Vec<Vec<i64>> {
    let mut stmt = c.prepare(sql).unwrap();
    let n = stmt.column_count();
    stmt.query_map([], |r| (0..n).map(|i| r.get::<_, i64>(i)).collect())
        .unwrap()
        .map(Result::unwrap)
        .collect()
}
/// No `alpha.sqlite` and no sidecar of it.
fn no_file(dir: &Path) {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        assert!(
            !dir.join(format!("alpha.sqlite{suffix}")).exists(),
            "alpha.sqlite{suffix}"
        );
    }
}
type Code = (String, Vec<(String, String)>);
/// An install row: version, sha256, bytes, `installed_at` and the optional members.
type InstallRow = (i64, String, Vec<u8>, i64, Vec<Option<String>>);
fn code(e: Refusal) -> Code {
    (
        e.code.to_string(),
        e.violations
            .iter()
            .map(|v| (v.code.to_string(), v.pointer.clone()))
            .collect(),
    )
}
fn plain(c: &str) -> Code {
    (c.to_string(), Vec::new())
}
fn violation(c: &str, p: &str) -> Code {
    (
        "schema_violation".into(),
        vec![(c.to_string(), p.to_string())],
    )
}
/// Carry `alpha` with version 1, run `f` and answer its refusal; no file is left.
fn refused_inside(f: impl FnOnce(&mut Carry<'_>) -> Result<(), Refusal>) -> Code {
    let t = Temp::new();
    let mut store = Store::open(&t.0).unwrap();
    let e = store
        .carry("alpha", &[carried(1, alpha_v1())], f)
        .unwrap_err();
    no_file(&t.0);
    assert!(Store::open(&t.0).unwrap().domains().is_empty());
    code(e)
}
fn initial(key: &str, revision: &str) -> CarriedEdit {
    edit(
        "item",
        key,
        obs(
            revision,
            Change::Initial,
            None,
            fields(&[("name", json!(key))]),
        ),
        30,
        1,
    )
}

#[test]
fn carry_makes_a_domain_file_with_every_install() {
    // spec: specs/ont/store-sql.md#R22
    // spec: specs/ont/store-sql.md#R25
    let t = Temp::new();
    let mut store = Store::open(&t.0).unwrap();
    // The earlier installs are carried as given: version 1 with an uppercase
    // sha256 of its own, every member of each install row.
    let mut v1 = carried(1, alpha_v1());
    v1.sha256 = v1.sha256.to_ascii_uppercase();
    v1.install = Install {
        installed_at: 7,
        source_repository: Some("example/alpha".into()),
        source_commit: Some("a".repeat(40)),
        source_path: Some("alpha.schema.json".into()),
        principal: Some("uid:0".into()),
        host: Some("host-a".into()),
        role: Some("lead".into()),
        client: Some("cli".into()),
        plan_sha256: Some("b".repeat(64)),
        request: Some("req-1".into()),
    };
    let installs = [v1.clone(), carried(2, alpha_v2()), carried(3, alpha_v3())];
    let answer = store.carry("alpha", &installs, |_| Ok(5)).unwrap();
    assert_eq!(answer, 5);
    assert_eq!(
        store.schema_set().pin("alpha").unwrap().sha256,
        sha(&alpha_v3())
    );
    // A domain with installs only.
    store
        .carry("beta", &[carried(1, fixture("beta.schema.json"))], |_| {
            Ok(())
        })
        .unwrap();
    drop(store);
    let reopened = Store::open(&t.0).unwrap();
    assert_eq!(reopened.domains(), vec!["alpha", "beta"]);
    let pin = reopened.schema_set().pin("alpha").unwrap();
    assert_eq!(
        (pin.domain.as_str(), pin.version, pin.sha256.clone()),
        ("alpha", 3, sha(&alpha_v3()))
    );
    assert_eq!(reopened.schema_set().pin("beta").unwrap().version, 1);
    let c = reopened.reader("alpha").unwrap();
    let rows: Vec<InstallRow> = c
        .prepare("SELECT version,sha256,bytes,installed_at,source_repository,source_commit,source_path,principal,host,role,client,plan_sha256,request FROM schema_installs ORDER BY version")
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                (4..13).map(|i| r.get(i)).collect::<Result<_, _>>()?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let expected: Vec<InstallRow> = installs
        .iter()
        .map(|i| {
            let m = &i.install;
            (
                i.version as i64,
                i.sha256.clone(),
                i.bytes.clone(),
                m.installed_at as i64,
                vec![
                    m.source_repository.clone(),
                    m.source_commit.clone(),
                    m.source_path.clone(),
                    m.principal.clone(),
                    m.host.clone(),
                    m.role.clone(),
                    m.client.clone(),
                    m.plan_sha256.clone(),
                    m.request.clone(),
                ],
            )
        })
        .collect();
    assert_eq!(rows, expected);
    // The views are the last install's: no `object_tag`.
    assert_eq!(
        strings(
            &c,
            "SELECT name FROM sqlite_schema WHERE type='view' ORDER BY name"
        ),
        vec![
            "link_item_backup",
            "link_item_shelf",
            "object_item",
            "object_shelf"
        ]
    );
}

#[test]
fn carry_edit_writes_rows_under_their_own_pin() {
    // spec: specs/ont/store-sql.md#R23
    // spec: specs/ont/store-sql.md#R25
    let t = Temp::new();
    let mut store = Store::open(&t.0).unwrap();
    let installs = [carried(1, alpha_v1()), carried(2, alpha_v2())];
    // `count` is retired by version 2 and a string label is refused by it.
    let i1 = obs(
        "r1",
        Change::Initial,
        None,
        fields(&[("name", json!("one")), ("count", json!(3))]),
    );
    let mut i2 = obs(
        "r2",
        Change::Update,
        Some("r1"),
        fields(&[("name", json!("one"))]),
    );
    i2.coverage = Coverage::Complete;
    i2.fresh_until = 99;
    let s1 = obs(
        "r1",
        Change::Initial,
        None,
        fields(&[("label", json!("red"))]),
    );
    let sequences = store
        .carry("alpha", &installs, |c| {
            let a = c.edit(&edit("item", "i1", i1.clone(), 5, 1))?;
            let b = c.edit(&edit("item", "i1", i2.clone(), 9, 2))?;
            let s = c.edit(&edit("shelf", "s1", s1.clone(), 11, 1))?;
            assert_eq!(c.head("item", "i1")?.unwrap().revision, "r2");
            Ok((a, b, s))
        })
        .unwrap();
    assert_eq!(sequences, (1, 2, 3));
    let rows = store.history("alpha", "item", "i1").unwrap();
    let pins: Vec<(u64, String, u64)> = rows
        .iter()
        .map(|r| (r.schema.version, r.schema.sha256.clone(), r.ingested_at))
        .collect();
    assert_eq!(
        pins,
        vec![(1, sha(&alpha_v1()), 5), (2, sha(&alpha_v2()), 9)]
    );
    assert_eq!(fold(&rows), vec![i1, i2.clone()]);
    let head = store.head("alpha", "item", "i1").unwrap().unwrap();
    assert_eq!(
        (
            head.revision.as_str(),
            head.sequence,
            head.fields,
            head.retracted
        ),
        ("r2", 2, i2.fields, false)
    );
    let shelf = store.history("alpha", "shelf", "s1").unwrap();
    assert_eq!(fold(&shelf), vec![s1]);
    // A later append writes under the latest pin.
    let s2 = obs(
        "r2",
        Change::Update,
        Some("r1"),
        fields(&[("label", json!(4))]),
    );
    store
        .write("alpha", |w| {
            w.append(&Edit {
                object_type: "shelf".into(),
                key: "s1".into(),
                scope: scope(),
                observation: s2,
                ingested_at: 12,
            })
        })
        .unwrap();
    let shelf = store.history("alpha", "shelf", "s1").unwrap();
    assert_eq!(
        shelf.iter().map(|r| r.schema.version).collect::<Vec<_>>(),
        vec![1, 2]
    );
}

#[test]
fn carry_action_keeps_its_seq_and_links_its_edits() {
    // spec: specs/ont/store-sql.md#R24
    let t = Temp::new();
    let mut store = Store::open(&t.0).unwrap();
    let unlinked = store
        .carry("alpha", &[carried(1, alpha_v1())], |c| {
            c.edit(&initial("i1", "r1"))?;
            c.edit(&initial("i2", "r1"))?;
            let a = c.action(&action(
                3,
                "act-3",
                json!([{"id": item_id("i1"), "revision": "r1", "change": "initial"}]),
            ))?;
            let b = c.action(&action(
                7,
                "act-7",
                json!([
                    {"id": item_id("i2"), "revision": "r1"},
                    {"id": item_id("i9"), "revision": "r1"}
                ]),
            ))?;
            Ok((a, b))
        })
        .unwrap();
    assert_eq!(unlinked, (0, 1));
    let c = reader(&t.0);
    assert_eq!(
        ints(
            &c,
            "SELECT action_seq,ordinal,history_sequence FROM action_edits ORDER BY action_seq,ordinal"
        ),
        vec![vec![3, 0, 1], vec![7, 0, 2]]
    );
    assert_eq!(
        strings(
            &c,
            "SELECT action_id||' '||action_type||' '||domain||' '||schema_domain||' '||schema_version||' '||outcome||' '||functions||' '||(code IS NULL) FROM action_log ORDER BY seq"
        ),
        vec![
            "act-3 add_item alpha alpha 1 applied [] 1",
            "act-7 add_item alpha alpha 1 applied [] 1"
        ]
    );
    let edits: Value =
        serde_json::from_str(&strings(&c, "SELECT edits FROM action_log WHERE seq=7")[0]).unwrap();
    assert_eq!(
        edits,
        json!([{"id": item_id("i2"), "revision": "r1"}, {"id": item_id("i9"), "revision": "r1"}])
    );
    drop(c);
    // A later action is logged after the carried ones.
    let seq = store
        .write("alpha", |w| {
            w.log_action(&ActionRow {
                action_id: Some("act-8".into()),
                action_type: "add_item".into(),
                actor: json!({}),
                submitted_at: 60,
                parameters: json!({}),
                basis: json!([]),
                edits: vec![],
                outcome: "applied".into(),
                code: None,
                failed: None,
                request_id: None,
                elapsed_ms: None,
                functions: vec![],
            })
        })
        .unwrap();
    assert_eq!(seq, 8);
}

#[test]
fn carry_refusals_leave_no_file() {
    // spec: specs/ont/store-sql.md#R22
    // spec: specs/ont/store-sql.md#R23
    // spec: specs/ont/store-sql.md#R24
    let t = Temp::new();
    let mut store = Store::open(&t.0).unwrap();
    let ok = |_: &mut Carry<'_>| Ok(());
    // Refusals before the file: each leaves no file.
    let before: Vec<(Vec<CarriedInstall>, &str, Code)> = vec![
        (vec![], "alpha", plain("schema_version_conflict")),
        (
            vec![carried(2, alpha_v2()), carried(1, alpha_v1())],
            "alpha",
            plain("schema_version_conflict"),
        ),
        (
            vec![carried(1, alpha_v1()), carried(1, alpha_v1())],
            "alpha",
            plain("schema_version_conflict"),
        ),
        (
            vec![CarriedInstall {
                version: 1,
                sha256: "0".repeat(64),
                bytes: b"{}".to_vec(),
                install: Install::default(),
            }],
            "alpha",
            ("schema_violation".into(), vec![]),
        ),
        (
            vec![CarriedInstall {
                sha256: "0".repeat(64),
                ..carried(1, alpha_v1())
            }],
            "alpha",
            plain("schema_pin_mismatch"),
        ),
        (
            vec![CarriedInstall {
                version: 4,
                ..carried(1, alpha_v1())
            }],
            "alpha",
            plain("schema_pin_mismatch"),
        ),
        (
            vec![carried(1, alpha_v1())],
            "beta",
            plain("schema_pin_mismatch"),
        ),
    ];
    for (installs, domain, expected) in before {
        let e = store.carry(domain, &installs, ok).unwrap_err();
        let mut got = code(e);
        if expected.1.is_empty() && got.0 == "schema_violation" {
            assert!(!got.1.is_empty());
            got.1.clear();
        }
        assert_eq!(got, expected, "{domain}");
        no_file(&t.0);
    }
    // An interface named like another domain's: the composed set refuses.
    let with_interface = |domain: &[u8]| {
        let mut s: Value = serde_json::from_slice(domain).unwrap();
        s["interfaces"] = json!({"thing": {"description": "A thing.", "properties": {}}});
        serde_json::to_vec(&s).unwrap()
    };
    store
        .carry(
            "beta",
            &[carried(1, with_interface(&fixture("beta.schema.json")))],
            ok,
        )
        .unwrap();
    let e = store
        .carry("alpha", &[carried(1, with_interface(&alpha_v1()))], ok)
        .unwrap_err();
    assert_eq!(e.code, "schema_violation");
    assert!(
        e.violations
            .iter()
            .any(|v| v.pointer == "/interfaces/thing")
    );
    no_file(&t.0);
    // A domain that has a file.
    let e = store
        .carry("beta", &[carried(1, fixture("beta.schema.json"))], ok)
        .unwrap_err();
    assert_eq!(code(e), plain("domain_exists"));

    // Refusals of `Carry::edit`, in its order.
    let item = |o: Observation| edit("item", "i1", o, 30, 1);
    let named = || fields(&[("name", json!("one"))]);
    let mut e = initial("i1", "r1");
    e.schema_version = 2;
    assert_eq!(
        refused_inside(|c| c.edit(&e).map(|_| ())),
        plain("unknown_schema_version")
    );
    assert_eq!(
        refused_inside(|c| c.edit(&initial("", "r1")).map(|_| ())),
        plain("invalid_request")
    );
    let mut o = obs("r1", Change::Initial, None, named());
    o.supersedes = Some("r0".into());
    assert_eq!(
        refused_inside(|c| c.edit(&item(o)).map(|_| ())),
        violation("invalid_change_kind", "/supersedes")
    );
    assert_eq!(
        refused_inside(|c| c
            .edit(&item(obs("", Change::Initial, None, named())))
            .map(|_| ())),
        plain("invalid_evidence")
    );
    assert_eq!(
        refused_inside(|c| c
            .edit(&edit(
                "nothing",
                "n1",
                obs("r1", Change::Initial, None, named()),
                30,
                1
            ))
            .map(|_| ())),
        violation("unknown_type", "/object_types/nothing")
    );
    let scoped = |scope: Scope| {
        let mut e = initial("i1", "r1");
        e.edit.scope = scope;
        e
    };
    let program = scoped(Scope::Program {
        namespace: namespace(),
        program_key: "p".into(),
    });
    assert_eq!(
        refused_inside(|c| c.edit(&program).map(|_| ())),
        violation("scope_domain_mismatch", "/scope")
    );
    let invalid = scoped(Scope::Domain {
        namespace: namespace(),
        domain: "alpha".into(),
        keys: BTreeMap::from([("team".to_string(), String::new())]),
    });
    assert_eq!(
        refused_inside(|c| c.edit(&invalid).map(|_| ())),
        violation("scope_domain_mismatch", "/scope")
    );
    let other = scoped(Scope::Domain {
        namespace: namespace(),
        domain: "beta".into(),
        keys: BTreeMap::new(),
    });
    assert_eq!(
        refused_inside(|c| c.edit(&other).map(|_| ())),
        violation("scope_domain_mismatch", "/scope/domain")
    );
    // Not checked: another namespace and other keys in a scope of this domain.
    let t2 = Temp::new();
    Store::open(&t2.0)
        .unwrap()
        .carry("alpha", &[carried(1, alpha_v1())], |c| {
            c.edit(&scoped(Scope::Domain {
                namespace: Namespace {
                    instance: "elsewhere".into(),
                    account: "x".into(),
                },
                domain: "alpha".into(),
                keys: BTreeMap::new(),
            }))
            .map(|_| ())
        })
        .unwrap();
    assert_eq!(
        refused_inside(|c| {
            c.edit(&initial("i1", "r1"))?;
            c.edit(&item(obs("r2", Change::Backfill, Some("r1"), named())))
                .map(|_| ())
        }),
        violation("invalid_change_kind", "/change")
    );
    assert_eq!(
        refused_inside(|c| {
            c.edit(&initial("i1", "r1"))?;
            c.edit(&item(obs("r1", Change::Update, Some("r1"), named())))
                .map(|_| ())
        }),
        plain("duplicate_revision")
    );
    let moved = scoped(Scope::Domain {
        namespace: namespace(),
        domain: "alpha".into(),
        keys: BTreeMap::from([("team".to_string(), "blue".to_string())]),
    });
    assert_eq!(
        refused_inside(|c| {
            c.edit(&initial("i1", "r1"))?;
            let mut e = moved.clone();
            e.edit.observation = obs("r2", Change::Update, Some("r1"), named());
            c.edit(&e).map(|_| ())
        }),
        plain("scope_conflict")
    );
    assert_eq!(
        refused_inside(|c| {
            c.edit(&initial("i1", "r1"))?;
            c.edit(&item(obs("r2", Change::Update, Some("r0"), named())))
                .map(|_| ())
        }),
        plain("revision_conflict")
    );
    assert_eq!(
        refused_inside(|c| {
            c.edit(&initial("i1", "r1"))?;
            c.edit(&item(obs(
                "r2",
                Change::Refresh,
                Some("r1"),
                fields(&[("name", json!("two"))]),
            )))
            .map(|_| ())
        }),
        violation("refresh_fields_differ", "/fields")
    );
    let mut far = obs("r1", Change::Initial, None, named());
    far.fresh_until = u64::MAX;
    assert_eq!(
        refused_inside(|c| c.edit(&item(far)).map(|_| ())),
        plain("value_out_of_range")
    );

    // Refusals of `Carry::action`.
    let one = || json!([{"id": item_id("i1"), "revision": "r1"}]);
    let mut a = action(1, "a1", one());
    a.schema_version = 2;
    assert_eq!(
        refused_inside(|c| c.action(&a).map(|_| ())),
        plain("unknown_schema_version")
    );
    assert_eq!(
        refused_inside(|c| c.action(&action(0, "a1", one())).map(|_| ())),
        plain("invalid_action_row")
    );
    assert_eq!(
        refused_inside(|c| {
            c.action(&action(5, "a1", json!([])))?;
            c.action(&action(5, "a2", json!([]))).map(|_| ())
        }),
        plain("invalid_action_row")
    );
    for edits in [
        json!({}),
        json!([1]),
        json!([{"revision": "r1"}]),
        json!([{"id": {"object_type": "item"}, "revision": "r1"}]),
        json!([{"id": item_id("i1"), "revision": 1}]),
    ] {
        assert_eq!(
            refused_inside(|c| c.action(&action(1, "a1", edits)).map(|_| ())),
            plain("invalid_action_row")
        );
    }
    assert_eq!(
        refused_inside(|c| {
            c.action(&action(1, "a1", json!([])))?;
            c.action(&action(2, "a1", json!([]))).map(|_| ())
        }),
        plain("duplicate_action_id")
    );
    assert_eq!(
        refused_inside(|c| {
            c.edit(&initial("i1", "r1"))?;
            c.action(&action(1, "a1", one()))?;
            c.action(&action(2, "a2", one())).map(|_| ())
        }),
        plain("unknown_edit")
    );
}
