//! Measure one `get`, ten single calls, and one `ont read` list of ten reads
//! (50 iterations each) over a disposable SQLite store installed with
//! `ontology/work.schema.json`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const NOW: u64 = 1_766_700_000;
const ITERS: usize = 50;

fn stats(mut xs: Vec<Duration>) -> (f64, f64, f64, f64) {
    xs.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let min = ms(xs[0]);
    let med = ms(xs[xs.len() / 2]);
    let p95 = ms(xs[(xs.len() * 95) / 100]);
    let max = ms(xs[xs.len() - 1]);
    (min, med, p95, max)
}

fn main() {
    let schema_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ontology/work.schema.json");
    let schema_bytes = std::fs::read(&schema_path).expect("read ontology/work.schema.json");
    let schema_len = schema_bytes.len();
    let schema: Value = serde_json::from_slice(&schema_bytes).expect("parse schema");
    let domain = schema["domain"].as_str().unwrap().to_string();
    let ns = schema["namespace"].clone();

    let dir = std::env::temp_dir().join(format!("ont-profile-read-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    let store = dir.display().to_string();

    let install = ont::run(
        &[
            "--sql-store".into(),
            store.clone(),
            "--now".into(),
            NOW.to_string(),
            "schema".into(),
            "install".into(),
            schema_path.display().to_string(),
        ],
        b"".as_slice(),
        0,
        0,
    );
    assert_eq!(
        install.code, 0,
        "install: {} {}",
        install.stdout, install.stderr
    );

    let id = |ty: &str, key: &str| {
        json!({
            "id": {
                "object_type": ty,
                "namespace": ns,
                "native_key": key
            }
        })
    };

    let single_calls: Vec<(Vec<String>, Vec<u8>)> = vec![
        (
            vec!["get".into()],
            id("hold", "h1").to_string().into_bytes(),
        ),
        (
            vec!["get".into()],
            id("intent", "i1").to_string().into_bytes(),
        ),
        (
            vec!["get".into()],
            id("unit", "u1").to_string().into_bytes(),
        ),
        (
            vec!["get".into()],
            id("request", "r1").to_string().into_bytes(),
        ),
        (
            vec!["search".into()],
            json!({"object_type":"hold","limit":5})
                .to_string()
                .into_bytes(),
        ),
        (
            vec!["search".into()],
            json!({"object_type":"intent","limit":5})
                .to_string()
                .into_bytes(),
        ),
        (
            vec!["search".into()],
            json!({"object_type":"unit","limit":5})
                .to_string()
                .into_bytes(),
        ),
        (
            vec!["log".into()],
            json!({"domain":domain,"limit":5}).to_string().into_bytes(),
        ),
        (vec!["fn".into(), "sql_work_brief".into()], b"{}".to_vec()),
        (vec!["fn".into(), "sql_merge_queue".into()], b"{}".to_vec()),
    ];

    let list_body = json!({
        "domain": domain,
        "reads": [
            { "op": "get", "request": id("hold", "h1") },
            { "op": "get", "request": id("intent", "i1") },
            { "op": "get", "request": id("unit", "u1") },
            { "op": "get", "request": id("request", "r1") },
            { "op": "search", "request": { "object_type": "hold", "limit": 5 } },
            { "op": "search", "request": { "object_type": "intent", "limit": 5 } },
            { "op": "search", "request": { "object_type": "unit", "limit": 5 } },
            { "op": "log", "request": { "domain": domain, "limit": 5 } },
            { "op": "fn", "name": "sql_work_brief", "request": {} },
            { "op": "fn", "name": "sql_merge_queue", "request": {} }
        ]
    })
    .to_string()
    .into_bytes();

    let run_cmd = |extra: &[String], stdin: &[u8]| {
        let mut args = vec![
            "--sql-store".into(),
            store.clone(),
            "--now".into(),
            NOW.to_string(),
        ];
        args.extend(extra.iter().cloned());
        ont::run(&args, stdin, 0, 0)
    };

    // Warm up once.
    let warm_get = run_cmd(&single_calls[0].0, &single_calls[0].1);
    assert!(warm_get.code == 0 || warm_get.code == 2);
    let warm_list = run_cmd(&["read".into()], &list_body);
    assert_eq!(
        warm_list.code, 0,
        "{} {}",
        warm_list.stdout, warm_list.stderr
    );

    // 1. Single get x50
    let mut one_get = Vec::with_capacity(ITERS);
    for _ in 0..ITERS {
        let t0 = Instant::now();
        let out = run_cmd(&single_calls[0].0, &single_calls[0].1);
        one_get.push(t0.elapsed());
        assert!(out.code == 0 || out.code == 2);
    }

    // 2. Ten single calls x50
    let mut ten_singles = Vec::with_capacity(ITERS);
    for _ in 0..ITERS {
        let t0 = Instant::now();
        for (args, stdin) in &single_calls {
            let out = run_cmd(args, stdin);
            assert!(
                out.code == 0 || out.code == 2,
                "{} {}",
                out.stdout,
                out.stderr
            );
        }
        ten_singles.push(t0.elapsed());
    }

    // 3. One list of ten reads x50
    let mut one_list = Vec::with_capacity(ITERS);
    for _ in 0..ITERS {
        let t0 = Instant::now();
        let out = run_cmd(&["read".into()], &list_body);
        one_list.push(t0.elapsed());
        assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    }

    let (g_min, g_med, g_p95, g_max) = stats(one_get);
    let (s_min, s_med, s_p95, s_max) = stats(ten_singles);
    let (l_min, l_med, l_p95, l_max) = stats(one_list);

    println!(
        "schema={} bytes={} domain={} iters={}",
        schema_path.display(),
        schema_len,
        domain,
        ITERS
    );
    println!("single_get_ms:  min={g_min:.3} median={g_med:.3} p95={g_p95:.3} max={g_max:.3}");
    println!("ten_singles_ms: min={s_min:.3} median={s_med:.3} p95={s_p95:.3} max={s_max:.3}");
    println!("one_list_ms:    min={l_min:.3} median={l_med:.3} p95={l_p95:.3} max={l_max:.3}");
    println!(
        "ratio_list_to_single_get={:.3}x speedup_vs_ten_singles={:.2}x",
        l_med / g_med,
        s_med / l_med
    );

    let _ = std::fs::remove_dir_all(&dir);
}
