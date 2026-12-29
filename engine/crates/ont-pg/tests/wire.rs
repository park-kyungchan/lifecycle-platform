//! The wire client against a mock PostgreSQL server on a loopback socket
//! or a Unix socket in a temporary directory (`specs/ont/store-pg.md` R1 to
//! R8, R35); offline.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use ont_pg::scram::{ScramClient, base64_decode, base64_encode, hi, hmac_sha256};
use ont_pg::wire::{MAX_PREPARED_STATEMENTS, OID_TEXT, OID_UNKNOWN};
use ont_pg::{Password, PgConfig, PgConn, PgError, PgParam, code_of};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixListener;
use std::thread::JoinHandle;
use std::time::Duration;

const PASSWORD: &str = "s3cret-Synthetic-PW";

fn read_msg(s: &mut impl Read) -> Option<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    s.read_exact(&mut head).ok()?;
    let len = i32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize - 4;
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).ok()?;
    Some((head[0], body))
}

fn send(s: &mut impl Write, tag: u8, body: &[u8]) {
    let mut out = vec![tag];
    out.extend_from_slice(&(body.len() as i32 + 4).to_be_bytes());
    out.extend_from_slice(body);
    let _ = s.write_all(&out);
}

fn auth(kind: i32, rest: &[u8]) -> Vec<u8> {
    [&kind.to_be_bytes()[..], rest].concat()
}

/// The startup message's parameters.
fn read_startup(s: &mut impl Read) -> Vec<(String, String)> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len).unwrap();
    let mut body = vec![0u8; i32::from_be_bytes(len) as usize - 4];
    s.read_exact(&mut body).unwrap();
    assert_eq!(&body[..4], &196_608i32.to_be_bytes());
    let words: Vec<String> = body[4..]
        .split(|b| *b == 0)
        .map(|w| String::from_utf8(w.to_vec()).unwrap())
        .collect();
    words
        .chunks(2)
        .filter(|c| c.len() == 2 && !c[0].is_empty())
        .map(|c| (c[0].clone(), c[1].clone()))
        .collect()
}

fn ready(s: &mut impl Write, status: u8) {
    send(s, b'Z', &[status]);
}

fn after_auth(s: &mut impl Write) {
    send(s, b'R', &auth(0, &[]));
    send(s, b'S', b"server_version\x0017.2\x00");
    send(s, b'K', &[0, 0, 0, 1, 0, 0, 0, 2]);
    ready(s, b'I');
}

/// The server side of SCRAM-SHA-256; `tamper` breaks its signature.
/// Answers whether the client's proof held.
fn scram_server(s: &mut TcpStream, password: &[u8], tamper: bool) -> bool {
    send(s, b'R', &auth(10, b"SCRAM-SHA-256\x00\x00"));
    let (tag, body) = read_msg(s).unwrap();
    assert_eq!(tag, b'p');
    let mech_end = body.iter().position(|b| *b == 0).unwrap();
    assert_eq!(&body[..mech_end], b"SCRAM-SHA-256");
    let first = String::from_utf8(body[mech_end + 5..].to_vec()).unwrap();
    let bare = first.strip_prefix("n,,").unwrap().to_string();
    assert!(bare.starts_with("n=,r="), "{bare}");
    let client_nonce = bare.strip_prefix("n=,r=").unwrap();
    let salt = b"synthetic-salt";
    let server_first = format!("r={client_nonce}srvNonce,s={},i=4096", base64_encode(salt));
    send(s, b'R', &auth(11, server_first.as_bytes()));
    let (tag, body) = read_msg(s).unwrap();
    assert_eq!(tag, b'p');
    let fin = String::from_utf8(body).unwrap();
    let (without_proof, proof) = fin.rsplit_once(",p=").unwrap();
    let salted = hi(password, salt, 4096);
    let stored: [u8; 32] = Sha256::digest(hmac_sha256(&salted, b"Client Key")).into();
    let auth_message = format!("{bare},{server_first},{without_proof}");
    let signature = hmac_sha256(&stored, auth_message.as_bytes());
    let key: Vec<u8> = base64_decode(proof)
        .unwrap()
        .iter()
        .zip(signature)
        .map(|(a, b)| a ^ b)
        .collect();
    let ok = Sha256::digest(&key)[..] == stored[..];
    let mut server_sig = hmac_sha256(
        &hmac_sha256(&salted, b"Server Key"),
        auth_message.as_bytes(),
    );
    if tamper {
        server_sig[0] ^= 1;
    }
    send(
        s,
        b'R',
        &auth(12, format!("v={}", base64_encode(&server_sig)).as_bytes()),
    );
    ok
}

fn mock<T: Send + 'static>(
    f: impl FnOnce(TcpStream) -> T + Send + 'static,
) -> (u16, JoinHandle<T>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || f(listener.accept().unwrap().0));
    (port, handle)
}

fn config(port: u16) -> PgConfig {
    let mut c = PgConfig::new("127.0.0.1", port, "ont_writer", "ont");
    c.password = Some(Password::new(PASSWORD));
    c.statement_timeout_ms = 5000;
    c
}

fn error_body(code: &str, message: &str) -> Vec<u8> {
    format!("SERROR\0C{code}\0M{message}\0\0").into_bytes()
}

// spec: specs/ont/store-pg.md#R3
#[test]
fn scram_matches_rfc_7677_example() {
    let mut c = ScramClient::new("user", b"pencil", "rOprNGfwEbeRWgbNEkqO");
    assert_eq!(c.client_first(), "n,,n=user,r=rOprNGfwEbeRWgbNEkqO");
    let server_first =
        "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
    assert_eq!(
        c.client_final(server_first).unwrap(),
        "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ="
    );
    assert_eq!(
        c.verify_server_final("v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4="),
        Ok(())
    );
    assert!(
        c.verify_server_final("v=7rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=")
            .is_err()
    );
    assert!(c.verify_server_final("e=invalid-proof").is_err());
    assert!(
        c.verify_server_final("v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=,e=other-error")
            .is_err()
    );
    // RFC 4231 test case 2.
    let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
    let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        hex,
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    for text in ["", "f", "fo", "foo", "foob", "fooba", "foobar"] {
        assert_eq!(
            base64_decode(&base64_encode(text.as_bytes())).unwrap(),
            text.as_bytes()
        );
    }
    assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    assert_eq!(base64_decode("Zm9=YmFy"), None);
    // A server nonce that does not extend the client's, or a bad count.
    let mut c = ScramClient::new("", b"pw", "abc");
    assert!(c.client_final("r=xyz,s=QUJD,i=4096").is_err());
    assert!(c.client_final("r=abcd,s=QUJD,i=0").is_err());
    assert!(c.client_final("r=abcd,s=QUJD,i=2000000").is_err());
    assert!(c.client_final("m=ext,r=abcd,s=QUJD,i=4096").is_err());
}

// spec: specs/ont/store-pg.md#R1
// spec: specs/ont/store-pg.md#R2
// spec: specs/ont/store-pg.md#R4
// spec: specs/ont/store-pg.md#R5
// spec: specs/ont/store-pg.md#R6
#[test]
fn connects_with_scram_and_runs_queries() {
    let (port, server) = mock(|mut s| {
        let startup = read_startup(&mut s);
        assert!(
            scram_server(&mut s, PASSWORD.as_bytes(), false),
            "client proof"
        );
        after_auth(&mut s);
        let mut log = vec![];
        // Simple query.
        let (tag, body) = read_msg(&mut s).unwrap();
        log.push((tag, body));
        send(&mut s, b'T', b"\x00\x01x\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x19\xff\xff\xff\xff\xff\xff\x00\x00");
        send(&mut s, b'D', b"\x00\x01\x00\x00\x00\x01a");
        send(&mut s, b'C', b"SELECT 1\0");
        ready(&mut s, b'I');
        // Extended query: Parse, Bind, Describe, Execute, Sync.
        for _ in 0..5 {
            log.push(read_msg(&mut s).unwrap());
        }
        send(&mut s, b'1', &[]);
        send(&mut s, b'2', &[]);
        send(&mut s, b'T', b"\x00\x02a\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x19\xff\xff\xff\xff\xff\xff\x00\x00b\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x19\xff\xff\xff\xff\xff\xff\x00\x00");
        send(&mut s, b'D', b"\x00\x02\x00\x00\x00\x01v\xff\xff\xff\xff");
        send(&mut s, b'C', b"SELECT 1\0");
        ready(&mut s, b'T');
        // An error in the extended query: the server skips to Sync.
        for _ in 0..5 {
            log.push(read_msg(&mut s).unwrap());
        }
        send(&mut s, b'1', &[]);
        send(&mut s, b'E', &error_body("23505", "duplicate key value"));
        ready(&mut s, b'E');
        // Rollback, savepoint, insert count.
        for _ in 0..2 {
            log.push(read_msg(&mut s).unwrap());
            send(&mut s, b'C', b"ROLLBACK\0");
            ready(&mut s, b'I');
        }
        for _ in 0..5 {
            log.push(read_msg(&mut s).unwrap());
        }
        send(&mut s, b'C', b"INSERT 0 3\0");
        ready(&mut s, b'I');
        log.push(read_msg(&mut s).unwrap());
        (startup, log)
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    assert_eq!(conn.transaction_status(), b'I');
    assert_eq!(conn.server_parameter("server_version"), Some("17.2"));
    let sets = conn.simple_query("SELECT 'a' AS x").unwrap();
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0].columns[0].name, "x");
    assert_eq!(sets[0].columns[0].type_oid, OID_TEXT);
    assert_eq!(sets[0].rows[0].get(0), Some("a"));
    let rows = conn
        .query(
            "SELECT $1, $2",
            &[PgParam::text("v"), PgParam::null(OID_UNKNOWN)],
        )
        .unwrap();
    assert_eq!(rows.rows[0].0, vec![Some("v".to_string()), None]);
    assert_eq!(conn.transaction_status(), b'T');
    let err = conn
        .execute("INSERT INTO t VALUES ($1)", &[PgParam::int8(7)])
        .unwrap_err();
    assert_eq!(
        (err.code, err.sqlstate.as_deref()),
        ("conflict", Some("23505"))
    );
    assert_eq!(conn.transaction_status(), b'E');
    conn.rollback().unwrap();
    assert!(conn.savepoint("Bad name").is_err());
    conn.rollback_to_savepoint("sp_1").unwrap();
    assert_eq!(conn.execute("INSERT", &[PgParam::bool(true)]).unwrap(), 3);
    assert!(conn.query("SELECT '\0'", &[]).is_err());
    assert!(
        conn.query("SELECT $1", &[PgParam::text("a\0b")])
            .unwrap_err()
            .message
            .contains("NUL")
    );
    drop(conn);
    let (startup, log) = server.join().unwrap();
    let get = |k: &str| {
        startup
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(get("user"), Some("ont_writer"));
    assert_eq!(get("database"), Some("ont"));
    assert_eq!(get("application_name"), Some("ont-pg"));
    assert_eq!(get("client_encoding"), Some("UTF8"));
    assert_eq!(get("statement_timeout"), Some("5000"));
    assert!(startup.iter().all(|(_, v)| !v.contains(PASSWORD)));
    assert_eq!(log[0], (b'Q', b"SELECT 'a' AS x\0".to_vec()));
    let tags: Vec<u8> = log[1..6].iter().map(|m| m.0).collect();
    assert_eq!(tags, b"PBDES");
    // Parse: names, text, two parameter types.
    assert_eq!(
        log[1].1,
        b"\0SELECT $1, $2\0\x00\x02\x00\x00\x00\x19\x00\x00\x00\x00".to_vec()
    );
    // Bind: no format codes (text), "v", NULL, text results.
    assert_eq!(
        log[2].1,
        b"\0\0\x00\x00\x00\x02\x00\x00\x00\x01v\xff\xff\xff\xff\x00\x00".to_vec()
    );
    assert_eq!(log[3].1, b"P\0".to_vec());
    assert_eq!(log[4].1, b"\0\x00\x00\x00\x00".to_vec());
    assert!(log[6].1.ends_with(b"\x00\x01\x00\x00\x00\x14"), "int8 type");
    assert!(log[7].1.ends_with(b"\x00\x00\x00\x017\x00\x00"));
    assert_eq!(log[11], (b'Q', b"ROLLBACK\0".to_vec()));
    assert_eq!(log[12], (b'Q', b"ROLLBACK TO SAVEPOINT sp_1\0".to_vec()));
    assert!(log[14].1.ends_with(b"\x00\x00\x00\x01t\x00\x00"));
    assert_eq!(log[18].0, b'X', "terminate on drop");
}

// spec: specs/ont/store-pg.md#R3
#[test]
fn refuses_other_methods_and_a_false_server() {
    for kind in [3, 5] {
        let (port, server) = mock(move |mut s| {
            read_startup(&mut s);
            send(&mut s, b'R', &auth(kind, b"salt"));
            read_msg(&mut s)
        });
        let err = PgConn::connect_for_test(&config(port)).unwrap_err();
        assert_eq!(err.code, "store_failure");
        assert!(err.message.contains("only SCRAM-SHA-256"), "{err}");
        assert_eq!(server.join().unwrap(), None, "no password message was sent");
    }
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        send(&mut s, b'R', &auth(10, b"SCRAM-SHA-256-PLUS\x00\x00"));
        read_msg(&mut s)
    });
    assert!(PgConn::connect_for_test(&config(port)).is_err());
    assert_eq!(server.join().unwrap(), None);
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        let ok = scram_server(&mut s, PASSWORD.as_bytes(), true);
        after_auth(&mut s);
        ok
    });
    let err = PgConn::connect_for_test(&config(port)).unwrap_err();
    assert!(err.message.contains("signature"), "{err}");
    assert!(server.join().unwrap());
    // A server that skips the final message cannot end the exchange.
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        send(&mut s, b'R', &auth(10, b"SCRAM-SHA-256\x00\x00"));
        read_msg(&mut s);
        after_auth(&mut s);
    });
    assert!(PgConn::connect_for_test(&config(port)).is_err());
    server.join().unwrap();
    // Trust: AuthenticationOk at once.
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        read_msg(&mut s)
    });
    let conn = PgConn::connect_for_test(&PgConfig::new("127.0.0.1", port, "u", "d")).unwrap();
    drop(conn);
    assert_eq!(server.join().unwrap().map(|m| m.0), Some(b'X'));
}

// spec: specs/ont/store-pg.md#R7
#[test]
fn maps_sqlstate_to_store_codes() {
    for (state, code) in [
        ("40001", "store_busy"),
        ("55P03", "store_busy"),
        ("57014", "store_busy"),
        ("23505", "conflict"),
        ("23503", "store_failure"),
        ("42P01", "store_failure"),
    ] {
        assert_eq!(code_of(state), code);
        let e = PgError::server(state, "m");
        assert_eq!(e.refusal().code, code);
        assert!(e.refusal().violations.is_empty());
    }
    let long = "é".repeat(300);
    assert!(PgError::server("XX000", &long).message.len() <= 200);
    assert_eq!(PgError::client("x").sqlstate, None);
    assert_eq!(
        PgError::server("40001", "could not serialize").to_string(),
        "store_busy (sqlstate 40001): could not serialize"
    );
}

// spec: specs/ont/store-pg.md#R8
#[test]
fn keeps_the_password_out_of_sight_and_breaks_on_bad_frames() {
    let c = config(1);
    assert!(!format!("{c:?}").contains(PASSWORD));
    assert!(format!("{c:?}").contains("Password(<redacted>)"));
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        send(&mut s, b'R', &auth(10, b"SCRAM-SHA-256\x00\x00"));
        read_msg(&mut s);
        send(
            &mut s,
            b'E',
            &error_body(
                "28P01",
                "password authentication failed for user \"ont_writer\"",
            ),
        );
    });
    let err = PgConn::connect_for_test(&config(port)).unwrap_err();
    server.join().unwrap();
    assert_eq!(err.sqlstate.as_deref(), Some("28P01"));
    assert!(!err.to_string().contains(PASSWORD) && !format!("{err:?}").contains(PASSWORD));
    // A bad length breaks the connection; later calls touch no socket.
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        read_msg(&mut s);
        s.write_all(&[b'Z', 0, 0, 0, 2]).unwrap();
        read_msg(&mut s)
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    assert_eq!(
        conn.simple_query("SELECT 1").unwrap_err().code,
        "store_failure"
    );
    let again = conn.simple_query("SELECT 1").unwrap_err();
    assert!(again.message.contains("broken"), "{again}");
    drop(conn);
    assert_eq!(server.join().unwrap(), None);
    // A truncated DataRow also breaks the connection so it cannot desync.
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        read_msg(&mut s);
        send(&mut s, b'D', b"\x00\x01\x00\x00\x00\x05ab");
        read_msg(&mut s)
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    assert_eq!(
        conn.simple_query("SELECT 1").unwrap_err().code,
        "store_failure"
    );
    assert!(
        conn.simple_query("SELECT 1")
            .unwrap_err()
            .message
            .contains("broken")
    );
    drop(conn);
    assert_eq!(server.join().unwrap(), None);
    // A FATAL ErrorResponse followed by immediate EOF preserves the SQLSTATE and breaks the connection.
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        read_msg(&mut s);
        send(
            &mut s,
            b'E',
            &error_body(
                "57P01",
                "terminating connection due to administrator command",
            ),
        );
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    let fatal = conn.simple_query("SELECT 1").unwrap_err();
    assert_eq!(fatal.sqlstate.as_deref(), Some("57P01"));
    assert!(fatal.message.contains("terminating connection"), "{fatal}");
    assert!(
        conn.simple_query("SELECT 1")
            .unwrap_err()
            .message
            .contains("broken")
    );
    drop(conn);
    server.join().unwrap();
    // A password file: its first line.
    let dir = std::env::temp_dir().join(format!("ont-pg-wire-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pw");
    std::fs::write(&file, format!("{PASSWORD}\nsecond\n")).unwrap();
    assert_eq!(Password::from_file(&file).unwrap(), Password::new(PASSWORD));
    let missing = Password::from_file(&dir.join("none")).unwrap_err();
    assert!(!missing.message.contains("none"));
    std::fs::remove_dir_all(&dir).unwrap();
}

// spec: specs/ont/store-pg.md#R35
#[test]
fn connects_over_unix_socket() {
    let dir = std::env::temp_dir().join(format!("ont-pg-unix-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let host = dir.to_str().unwrap().to_string();
    // Peer authentication: AuthenticationOk without SASL, then a query.
    let listener = UnixListener::bind(dir.join(".s.PGSQL.5432")).unwrap();
    let server = std::thread::spawn(move || {
        let mut s = listener.accept().unwrap().0;
        let startup = read_startup(&mut s);
        after_auth(&mut s);
        let query = read_msg(&mut s).unwrap();
        send(&mut s, b'T', b"\x00\x01x\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x17\x00\x04\xff\xff\xff\xff\x00\x00");
        send(&mut s, b'D', b"\x00\x01\x00\x00\x00\x011");
        send(&mut s, b'C', b"SELECT 1\0");
        ready(&mut s, b'I');
        (startup, query, read_msg(&mut s))
    });
    let mut c = PgConfig::new(&host, 5432, "ont_engine", "corpus");
    c.connect_timeout = Duration::from_secs(5);
    let mut conn = PgConn::connect_for_test(&c).unwrap();
    assert_eq!(conn.server_parameter("server_version"), Some("17.2"));
    let sets = conn.simple_query("SELECT 1 AS x").unwrap();
    assert_eq!(sets[0].rows[0].get(0), Some("1"));
    drop(conn);
    let (startup, query, last) = server.join().unwrap();
    assert!(startup.contains(&("user".to_string(), "ont_engine".to_string())));
    assert!(startup.contains(&("database".to_string(), "corpus".to_string())));
    assert_eq!(query, (b'Q', b"SELECT 1 AS x\0".to_vec()));
    assert_eq!(last.map(|m| m.0), Some(b'X'), "terminate on drop");
    std::fs::remove_file(dir.join(".s.PGSQL.5432")).unwrap();
    // A socket that asks for SCRAM gets no password it does not have.
    let listener = UnixListener::bind(dir.join(".s.PGSQL.5433")).unwrap();
    let server = std::thread::spawn(move || {
        let mut s = listener.accept().unwrap().0;
        read_startup(&mut s);
        send(&mut s, b'R', &auth(10, b"SCRAM-SHA-256\x00\x00"));
        read_msg(&mut s)
    });
    let err =
        PgConn::connect_for_test(&PgConfig::new(&host, 5433, "ont_engine", "corpus")).unwrap_err();
    assert_eq!(err.code, "store_failure");
    assert!(err.message.contains("password"), "{err}");
    assert_eq!(server.join().unwrap(), None);
    std::fs::remove_file(dir.join(".s.PGSQL.5433")).unwrap();
    // The read timeout applies as over TCP: a silent server breaks the call.
    let listener = UnixListener::bind(dir.join(".s.PGSQL.5434")).unwrap();
    let (done, wait) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let mut s = listener.accept().unwrap().0;
        read_startup(&mut s);
        after_auth(&mut s);
        read_msg(&mut s);
        let _ = wait.recv_timeout(Duration::from_secs(30));
    });
    let mut c = PgConfig::new(&host, 5434, "ont_engine", "corpus");
    c.io_timeout = Some(Duration::from_millis(200));
    let mut conn = PgConn::connect_for_test(&c).unwrap();
    let err = conn.simple_query("SELECT 1").unwrap_err();
    assert_eq!(err.code, "store_failure");
    assert!(err.message.contains("store connection failed"), "{err}");
    assert!(
        conn.simple_query("SELECT 1")
            .unwrap_err()
            .message
            .contains("broken")
    );
    drop(conn);
    done.send(()).unwrap();
    server.join().unwrap();
    std::fs::remove_file(dir.join(".s.PGSQL.5434")).unwrap();
    // No socket, or no directory: the same refusal as a closed TCP port.
    for missing in [host.clone(), format!("{host}/none")] {
        let err = PgConn::connect_for_test(&PgConfig::new(&missing, 5432, "ont_engine", "corpus"))
            .unwrap_err();
        assert_eq!(err.code, "store_failure");
        assert_eq!(err.message, "cannot connect to the store");
        assert!(!err.message.contains(&host), "no path in the error");
    }
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let tcp = PgConn::connect_for_test(&PgConfig::new("127.0.0.1", port, "u", "d")).unwrap_err();
    assert_eq!(tcp.code, "store_failure");
    assert_eq!(tcp.message, "cannot connect to the store");
    std::fs::remove_dir_all(&dir).unwrap();
}

fn cstr_at(b: &[u8], at: &mut usize) -> String {
    let end = *at + b[*at..].iter().position(|x| *x == 0).unwrap();
    let s = String::from_utf8(b[*at..end].to_vec()).unwrap();
    *at = end + 1;
    s
}

fn send_one_row(s: &mut impl Write, val: &str) {
    send(
        s,
        b'T',
        b"\x00\x01x\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x19\xff\xff\xff\xff\xff\xff\x00\x00",
    );
    let mut body = vec![0, 1];
    body.extend_from_slice(&(val.len() as i32).to_be_bytes());
    body.extend_from_slice(val.as_bytes());
    send(s, b'D', &body);
    send(s, b'C', b"SELECT 1\0");
}

// spec: specs/ont/store-pg.md#R4
// spec: specs/ont/store-pg.md#R5
#[test]
fn prepared_cache_hits_separates_oids_and_handles_errors() {
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        let mut batches: Vec<Vec<(u8, String)>> = Vec::new();
        let mut cur: Vec<(u8, String)> = Vec::new();
        let mut call = 0usize;
        while let Some((tag, body)) = read_msg(&mut s) {
            match tag {
                b'P' => {
                    let mut at = 0;
                    let name = cstr_at(&body, &mut at);
                    let sql = cstr_at(&body, &mut at);
                    cur.push((b'P', format!("{name}:{sql}")));
                }
                b'B' => {
                    let mut at = 0;
                    cstr_at(&body, &mut at);
                    let name = cstr_at(&body, &mut at);
                    cur.push((b'B', name));
                }
                b'C' => {
                    let mut at = 1;
                    let name = cstr_at(&body, &mut at);
                    cur.push((b'C', name));
                }
                b'S' => {
                    call += 1;
                    let has_parse = cur.iter().any(|(t, _)| *t == b'P');
                    let has_close = cur.iter().any(|(t, _)| *t == b'C');
                    if has_close {
                        send(&mut s, b'3', &[]);
                    }
                    match call {
                        // 1: miss, ok
                        // 2: hit, ok (no Parse)
                        // 3: different param_oid -> miss, ok
                        1..=3 => {
                            if has_parse {
                                send(&mut s, b'1', &[]);
                            }
                            send(&mut s, b'2', &[]);
                            send_one_row(&mut s, &format!("ok-{call}"));
                            ready(&mut s, b'I');
                        }
                        // 4: Parse error (no ParseComplete!)
                        4 => {
                            send(&mut s, b'E', &error_body("42601", "syntax error"));
                            ready(&mut s, b'I');
                        }
                        // 5: retry same bad SQL -> MUST re-Parse (not cached)
                        5 => {
                            if has_parse {
                                send(&mut s, b'1', &[]);
                            }
                            send(&mut s, b'2', &[]);
                            send_one_row(&mut s, "fixed");
                            ready(&mut s, b'I');
                        }
                        // 6: Parse succeeds, Execute fails (must stay cached!)
                        6 => {
                            send(&mut s, b'1', &[]);
                            send(&mut s, b'2', &[]);
                            send(&mut s, b'E', &error_body("57014", "timeout"));
                            ready(&mut s, b'I');
                        }
                        // 7: same SQL+oids -> cache hit (omits Parse!)
                        7 => {
                            assert!(!has_parse, "statement should be cached after ParseComplete");
                            send(&mut s, b'2', &[]);
                            send_one_row(&mut s, "after-exec-err");
                            ready(&mut s, b'I');
                        }
                        // 8: after clear_prepared -> Close pipelined + Parse sent
                        8 => {
                            assert!(has_close, "clear_prepared should pipeline Close");
                            assert!(has_parse, "clear_prepared should force Parse");
                            send(&mut s, b'1', &[]);
                            send(&mut s, b'2', &[]);
                            send_one_row(&mut s, "after-clear");
                            ready(&mut s, b'I');
                        }
                        _ => unreachable!("unexpected call {call}"),
                    }
                    batches.push(std::mem::take(&mut cur));
                }
                b'X' => break,
                _ => {}
            }
        }
        batches
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    // 1: miss
    let r1 = conn
        .query_prepared("SELECT $1", &[PgParam::text("a")])
        .unwrap();
    assert_eq!(r1.rows[0].get(0), Some("ok-1"));
    // 2: hit
    let r2 = conn
        .query_prepared("SELECT $1", &[PgParam::text("b")])
        .unwrap();
    assert_eq!(r2.rows[0].get(0), Some("ok-2"));
    // 3: different param_oid -> miss
    let r3 = conn
        .query_prepared("SELECT $1", &[PgParam::int8(1)])
        .unwrap();
    assert_eq!(r3.rows[0].get(0), Some("ok-3"));
    // 4: Parse error -> not cached
    let e4 = conn.query_prepared("BAD SQL", &[]).unwrap_err();
    assert_eq!(e4.sqlstate.as_deref(), Some("42601"));
    // 5: re-Parses
    let r5 = conn.query_prepared("BAD SQL", &[]).unwrap();
    assert_eq!(r5.rows[0].get(0), Some("fixed"));
    // 6: ParseComplete then Execute error -> stays cached
    let e6 = conn.query_prepared("SELECT 'slow'", &[]).unwrap_err();
    assert_eq!(e6.sqlstate.as_deref(), Some("57014"));
    // 7: cache hit
    let r7 = conn.query_prepared("SELECT 'slow'", &[]).unwrap();
    assert_eq!(r7.rows[0].get(0), Some("after-exec-err"));
    // 8: clear_prepared pipelines Close for all cached statements and re-Parses
    conn.clear_prepared();
    let r8 = conn.query_prepared("SELECT 'slow'", &[]).unwrap();
    assert_eq!(r8.rows[0].get(0), Some("after-clear"));
    drop(conn);
    let batches = server.join().unwrap();
    assert!(batches[0].iter().any(|(t, _)| *t == b'P'));
    assert!(!batches[1].iter().any(|(t, _)| *t == b'P'));
    assert_eq!(batches[0][0].1, "ont_s1:SELECT $1");
    assert_eq!(batches[1][0].1, "ont_s1");
    assert!(batches[2].iter().any(|(t, _)| *t == b'P'));
    assert_eq!(batches[2][0].1, "ont_s2:SELECT $1");
    assert!(batches[3].iter().any(|(t, _)| *t == b'P'));
    assert!(batches[4].iter().any(|(t, _)| *t == b'P'));
    assert!(batches[5].iter().any(|(t, _)| *t == b'P'));
    assert!(!batches[6].iter().any(|(t, _)| *t == b'P'));
    let closed_count = batches[7].iter().filter(|(t, _)| *t == b'C').count();
    assert_eq!(closed_count, 4);
}

// spec: specs/ont/store-pg.md#R4
#[test]
fn prepared_cache_evicts_lru_and_retries_stale_once() {
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        let mut closed = Vec::new();
        let mut parses = Vec::new();
        let mut cur: Vec<(u8, String)> = Vec::new();
        let mut call = 0usize;
        while let Some((tag, body)) = read_msg(&mut s) {
            match tag {
                b'P' => {
                    let mut at = 0;
                    let name = cstr_at(&body, &mut at);
                    let sql = cstr_at(&body, &mut at);
                    cur.push((b'P', format!("{name}:{sql}")));
                    parses.push((call + 1, name, sql));
                }
                b'C' => {
                    let mut at = 1;
                    let name = cstr_at(&body, &mut at);
                    cur.push((b'C', name.clone()));
                    closed.push((call + 1, name));
                }
                b'S' => {
                    call += 1;
                    let has_parse = cur.iter().any(|(t, _)| *t == b'P');
                    let has_close = cur.iter().any(|(t, _)| *t == b'C');
                    if has_close {
                        send(&mut s, b'3', &[]);
                    }
                    // Calls 1..=65: fill cache (64) + touch 0 + insert 64 (evicts 1).
                    // Call 66: 26000 on hit -> 67 retry succeeds.
                    // Call 68: 0A000 on hit -> 69 retry succeeds (with Close).
                    // Call 70: 26000 -> 71 retry also 26000 -> returns error (no 2nd retry).
                    match call {
                        67 => {
                            assert!(!has_parse, "expected hit on stmt_64");
                            send(&mut s, b'E', &error_body("26000", "missing"));
                            ready(&mut s, b'I');
                        }
                        69 => {
                            assert!(!has_parse, "expected hit after 26000 retry");
                            send(&mut s, b'E', &error_body("0A000", "plan changed"));
                            ready(&mut s, b'I');
                        }
                        70 => {
                            assert!(has_close, "0A000 retry must pipeline Close");
                            assert!(has_parse);
                            send(&mut s, b'1', &[]);
                            send(&mut s, b'2', &[]);
                            send_one_row(&mut s, "rebuilt");
                            ready(&mut s, b'I');
                        }
                        71 | 72 => {
                            send(&mut s, b'E', &error_body("26000", "still missing"));
                            ready(&mut s, b'I');
                        }
                        _ => {
                            if has_parse {
                                send(&mut s, b'1', &[]);
                            }
                            send(&mut s, b'2', &[]);
                            send_one_row(&mut s, "ok");
                            ready(&mut s, b'I');
                        }
                    }
                    cur.clear();
                }
                b'X' => break,
                _ => {}
            }
        }
        (closed, parses)
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    for i in 0..MAX_PREPARED_STATEMENTS {
        conn.query_prepared(&format!("SELECT {i}"), &[]).unwrap();
    }
    // Touch SQL 0 so SQL 1 becomes LRU (call 65).
    conn.query_prepared("SELECT 0", &[]).unwrap();
    // Insert SQL 64 -> evicts ont_s2 ("SELECT 1") (call 66).
    conn.query_prepared("SELECT 64", &[]).unwrap();
    // 26000 on SELECT 64 -> retries once and succeeds (calls 67, 68).
    assert_eq!(
        conn.query_prepared("SELECT 64", &[]).unwrap().rows[0].get(0),
        Some("ok")
    );
    // 0A000 on SELECT 64 -> queues Close, retries once and succeeds (calls 69, 70).
    assert_eq!(
        conn.query_prepared("SELECT 64", &[]).unwrap().rows[0].get(0),
        Some("rebuilt")
    );
    // Double 26000 -> fails after single retry (calls 71, 72).
    let err = conn.query_prepared("SELECT 64", &[]).unwrap_err();
    assert_eq!(err.sqlstate.as_deref(), Some("26000"));
    drop(conn);
    let (closed, _) = server.join().unwrap();
    assert_eq!(closed[0], (66, "ont_s2".to_string()));
    assert!(closed.iter().any(|(c, _)| *c == 70));
}

// spec: specs/ont/store-pg.md#R4
#[test]
fn unacknowledged_close_is_resent_after_error() {
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        let mut closed_batches: Vec<Vec<String>> = Vec::new();
        let mut cur_closes: Vec<String> = Vec::new();
        let mut call = 0usize;
        while let Some((tag, body)) = read_msg(&mut s) {
            match tag {
                b'C' => {
                    let mut at = 1;
                    cur_closes.push(cstr_at(&body, &mut at));
                }
                b'S' => {
                    call += 1;
                    match call {
                        // 1: prepare ont_s1
                        1 => {
                            send(&mut s, b'1', &[]);
                            send(&mut s, b'2', &[]);
                            send_one_row(&mut s, "ok");
                            ready(&mut s, b'I');
                        }
                        // 2: client sends Close(ont_s1) + Parse; server errors
                        //    BEFORE emitting CloseComplete!
                        2 => {
                            send(&mut s, b'E', &error_body("XX000", "boom before close"));
                            ready(&mut s, b'I');
                        }
                        // 3: client MUST resend Close(ont_s1); server acks with b'3'.
                        3 => {
                            send(&mut s, b'3', &[]);
                            send(&mut s, b'1', &[]);
                            send(&mut s, b'2', &[]);
                            send_one_row(&mut s, "ok-after-resend");
                            ready(&mut s, b'I');
                        }
                        // 4: acked Close must NOT be sent again.
                        4 => {
                            send(&mut s, b'2', &[]);
                            send_one_row(&mut s, "no-extra-close");
                            ready(&mut s, b'I');
                        }
                        _ => unreachable!("unexpected call {call}"),
                    }
                    closed_batches.push(std::mem::take(&mut cur_closes));
                }
                b'X' => break,
                _ => {}
            }
        }
        closed_batches
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    conn.query_prepared("SELECT 1", &[]).unwrap();
    conn.clear_prepared();
    let err = conn.query_prepared("SELECT 2", &[]).unwrap_err();
    assert_eq!(err.sqlstate.as_deref(), Some("XX000"));
    assert_eq!(
        conn.query_prepared("SELECT 2", &[]).unwrap().rows[0].get(0),
        Some("ok-after-resend")
    );
    assert_eq!(
        conn.query_prepared("SELECT 2", &[]).unwrap().rows[0].get(0),
        Some("no-extra-close")
    );
    drop(conn);
    let closed_batches = server.join().unwrap();
    assert_eq!(closed_batches[0], Vec::<String>::new());
    assert_eq!(closed_batches[1], vec!["ont_s1".to_string()]);
    assert_eq!(closed_batches[2], vec!["ont_s1".to_string()]);
    assert_eq!(closed_batches[3], Vec::<String>::new());
}

// spec: specs/ont/store-pg.md#R4
#[test]
fn stale_statement_inside_failed_tx_does_not_retry() {
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        let mut batches: Vec<(bool, Vec<String>)> = Vec::new();
        let mut has_parse = false;
        let mut closes: Vec<String> = Vec::new();
        let mut call = 0usize;
        while let Some((tag, body)) = read_msg(&mut s) {
            match tag {
                b'P' => has_parse = true,
                b'C' => {
                    let mut at = 1;
                    closes.push(cstr_at(&body, &mut at));
                }
                b'Q' => {
                    send(&mut s, b'C', b"ROLLBACK\0");
                    ready(&mut s, b'I');
                }
                b'S' => {
                    call += 1;
                    if !closes.is_empty() {
                        for _ in &closes {
                            send(&mut s, b'3', &[]);
                        }
                    }
                    match call {
                        1 => {
                            send(&mut s, b'1', &[]);
                            send(&mut s, b'2', &[]);
                            send_one_row(&mut s, "cached-26000");
                            ready(&mut s, b'T');
                        }
                        // 2: 26000 inside tx -> ReadyForQuery 'E' (must NOT retry!)
                        2 => {
                            send(&mut s, b'E', &error_body("26000", "missing in tx"));
                            ready(&mut s, b'E');
                        }
                        // 3: after rollback, cache was evicted so client re-Parses
                        3 => {
                            send(&mut s, b'1', &[]);
                            send(&mut s, b'2', &[]);
                            send_one_row(&mut s, "cached-0A000");
                            ready(&mut s, b'T');
                        }
                        // 4: 0A000 inside tx -> ReadyForQuery 'E' (must NOT retry!)
                        4 => {
                            send(&mut s, b'E', &error_body("0A000", "plan changed in tx"));
                            ready(&mut s, b'E');
                        }
                        // 5: after rollback, Close queued and client re-Parses
                        5 => {
                            send(&mut s, b'1', &[]);
                            send(&mut s, b'2', &[]);
                            send_one_row(&mut s, "ok-after-rollback");
                            ready(&mut s, b'I');
                        }
                        _ => unreachable!("unexpected call {call}"),
                    }
                    batches.push((has_parse, std::mem::take(&mut closes)));
                    has_parse = false;
                }
                b'X' => break,
                _ => {}
            }
        }
        batches
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    conn.query_prepared("SELECT 1", &[]).unwrap();
    let e2 = conn.query_prepared("SELECT 1", &[]).unwrap_err();
    assert_eq!(e2.sqlstate.as_deref(), Some("26000"));
    assert_eq!(conn.transaction_status(), b'E');
    conn.rollback().unwrap();
    conn.query_prepared("SELECT 1", &[]).unwrap();
    let e4 = conn.query_prepared("SELECT 1", &[]).unwrap_err();
    assert_eq!(e4.sqlstate.as_deref(), Some("0A000"));
    assert_eq!(conn.transaction_status(), b'E');
    conn.rollback().unwrap();
    assert_eq!(
        conn.query_prepared("SELECT 1", &[]).unwrap().rows[0].get(0),
        Some("ok-after-rollback")
    );
    drop(conn);
    let batches = server.join().unwrap();
    assert_eq!(batches.len(), 5);
    assert!(batches[0].0 && !batches[1].0);
    assert!(batches[2].0 && !batches[3].0);
    assert!(batches[4].0 && batches[4].1 == vec!["ont_s2".to_string()]);
}

// spec: specs/ont/store-pg.md#R4
#[test]
fn query_raw_formats_reads_binary_bytea_and_text_columns() {
    let raw_payload = vec![0x00u8, 0x01, 0x7f, 0x80, 0xff, b'{', b'}'];
    let payload_copy = raw_payload.clone();
    let (port, server) = mock(move |mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        let mut requested_formats = Vec::new();
        while let Some((tag, body)) = read_msg(&mut s) {
            match tag {
                b'B' => {
                    let mut at = 0;
                    let _ = cstr_at(&body, &mut at); // portal
                    let _ = cstr_at(&body, &mut at); // stmt
                    let pfmt = i16::from_be_bytes([body[at], body[at + 1]]);
                    at += 2 + 2 * pfmt as usize;
                    let npar = i16::from_be_bytes([body[at], body[at + 1]]);
                    at += 2;
                    for _ in 0..npar {
                        let l = i32::from_be_bytes(body[at..at + 4].try_into().unwrap());
                        at += 4;
                        if l > 0 {
                            at += l as usize;
                        }
                    }
                    let rfmt = i16::from_be_bytes([body[at], body[at + 1]]);
                    at += 2;
                    for _ in 0..rfmt {
                        requested_formats.push(i16::from_be_bytes([body[at], body[at + 1]]));
                        at += 2;
                    }
                }
                b'S' => {
                    send(&mut s, b'1', &[]);
                    send(&mut s, b'2', &[]);
                    let mut desc = 3i16.to_be_bytes().to_vec();
                    for (name, oid, fmt) in [
                        ("version", 20i32, 0i16),
                        ("sha256", 25i32, 0i16),
                        ("bytes", 17i32, 1i16),
                    ] {
                        desc.extend_from_slice(name.as_bytes());
                        desc.push(0);
                        desc.extend_from_slice(&0i32.to_be_bytes());
                        desc.extend_from_slice(&0i16.to_be_bytes());
                        desc.extend_from_slice(&oid.to_be_bytes());
                        desc.extend_from_slice(&(-1i16).to_be_bytes());
                        desc.extend_from_slice(&(-1i32).to_be_bytes());
                        desc.extend_from_slice(&fmt.to_be_bytes());
                    }
                    send(&mut s, b'T', &desc);
                    let mut row = 3i16.to_be_bytes().to_vec();
                    for bytes in [b"52".as_slice(), b"abc".as_slice(), payload_copy.as_slice()] {
                        row.extend_from_slice(&(bytes.len() as i32).to_be_bytes());
                        row.extend_from_slice(bytes);
                    }
                    send(&mut s, b'D', &row);
                    send(&mut s, b'C', b"SELECT 1\0");
                    ready(&mut s, b'I');
                }
                b'X' => break,
                _ => {}
            }
        }
        requested_formats
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    let res = conn
        .query_raw_formats("SELECT version, sha256, bytes FROM t", &[], &[0, 0, 1])
        .unwrap();
    assert_eq!(res.format_codes, vec![0, 0, 1]);
    assert_eq!(res.rows.len(), 1);
    assert_eq!(res.rows[0][0].as_deref(), Some(b"52".as_slice()));
    assert_eq!(res.rows[0][1].as_deref(), Some(b"abc".as_slice()));
    assert_eq!(res.rows[0][2].as_deref(), Some(raw_payload.as_slice()));
    drop(conn);
    assert_eq!(server.join().unwrap(), vec![0, 0, 1]);

    // Verify fast bytea_bytes decoder handles lowercase, uppercase, empty, and rejects invalid hex.
    assert_eq!(
        ont_pg::wire::bytea_bytes("\\x00aFff"),
        Some(vec![0x00, 0xaf, 0xff])
    );
    assert_eq!(ont_pg::wire::bytea_bytes("\\x"), Some(vec![]));
    assert_eq!(ont_pg::wire::bytea_bytes("\\x0"), None);
    assert_eq!(ont_pg::wire::bytea_bytes("\\xzz"), None);
    assert_eq!(ont_pg::wire::bytea_bytes("00"), None);
}

// spec: specs/ont/store-pg.md#R6
// spec: specs/ont/store-pg.md#R7
#[test]
fn commit_checks_command_tag_and_reports_unknown_on_lost_connection() {
    // 1. Server closes the socket right after receiving COMMIT.
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        let (tag, body) = read_msg(&mut s).unwrap();
        assert_eq!(tag, b'Q');
        assert_eq!(body, b"COMMIT\0");
        drop(s);
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    let err = conn.commit().unwrap_err();
    assert_eq!(err.code, "store_commit_unknown", "{err}");
    assert!(conn.is_broken());
    // A second call on the already-broken connection never claims commit_unknown.
    let again = conn.commit().unwrap_err();
    assert_eq!(again.code, "store_failure", "{again}");
    assert!(again.message.contains("broken"), "{again}");
    server.join().unwrap();

    // 2. Server answers COMMIT with the tag ROLLBACK (aborted transaction).
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        let (tag, body) = read_msg(&mut s).unwrap();
        assert_eq!(tag, b'Q');
        assert_eq!(body, b"COMMIT\0");
        send(&mut s, b'C', b"ROLLBACK\0");
        ready(&mut s, b'I');
        read_msg(&mut s)
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    let err = conn.commit().unwrap_err();
    assert_eq!(err.code, "store_failure", "{err}");
    assert_eq!(err.message, "transaction was rolled back at commit");
    assert!(!conn.is_broken());
    drop(conn);
    assert_eq!(server.join().unwrap().map(|m| m.0), Some(b'X'));

    // 3. Server answers COMMIT with EmptyQueryResponse (no COMMIT tag).
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        let (tag, body) = read_msg(&mut s).unwrap();
        assert_eq!(tag, b'Q');
        assert_eq!(body, b"COMMIT\0");
        send(&mut s, b'I', &[]);
        ready(&mut s, b'I');
        read_msg(&mut s)
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    let err = conn.commit().unwrap_err();
    assert_eq!(err.code, "store_failure", "{err}");
    assert_eq!(err.message, "transaction was rolled back at commit");
    assert!(!conn.is_broken());
    drop(conn);
    assert_eq!(server.join().unwrap().map(|m| m.0), Some(b'X'));

    // 4. Server answers COMMIT with ErrorResponse + ReadyForQuery (not broken).
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        let (tag, body) = read_msg(&mut s).unwrap();
        assert_eq!(tag, b'Q');
        assert_eq!(body, b"COMMIT\0");
        send(&mut s, b'E', &error_body("40001", "could not serialize"));
        ready(&mut s, b'I');
        read_msg(&mut s)
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    let err = conn.commit().unwrap_err();
    assert_eq!(err.code, "store_busy", "{err}");
    assert!(!conn.is_broken());
    drop(conn);
    assert_eq!(server.join().unwrap().map(|m| m.0), Some(b'X'));

    // 5. Server answers COMMIT with the tag COMMIT.
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        let (tag, body) = read_msg(&mut s).unwrap();
        assert_eq!(tag, b'Q');
        assert_eq!(body, b"COMMIT\0");
        send(&mut s, b'C', b"COMMIT\0");
        ready(&mut s, b'I');
        read_msg(&mut s)
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    conn.commit().unwrap();
    assert!(!conn.is_broken());
    drop(conn);
    assert_eq!(server.join().unwrap().map(|m| m.0), Some(b'X'));

    // 6. Server answers COMMIT with non-fatal ERROR (40001) and drops socket before ReadyForQuery.
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        let (tag, body) = read_msg(&mut s).unwrap();
        assert_eq!(tag, b'Q');
        assert_eq!(body, b"COMMIT\0");
        send(&mut s, b'E', &error_body("40001", "could not serialize"));
        drop(s);
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    let err = conn.commit().unwrap_err();
    assert_eq!(err.code, "store_busy", "{err}");
    assert_eq!(err.sqlstate.as_deref(), Some("40001"), "{err}");
    assert!(conn.is_broken());
    server.join().unwrap();

    // 7. Server answers COMMIT with FATAL (57P01) and drops socket before ReadyForQuery.
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        let (tag, body) = read_msg(&mut s).unwrap();
        assert_eq!(tag, b'Q');
        assert_eq!(body, b"COMMIT\0");
        send(&mut s, b'E', b"VFATAL\0C57P01\0Mterminating connection\0\0");
        drop(s);
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    let err = conn.commit().unwrap_err();
    assert_eq!(err.code, "store_commit_unknown", "{err}");
    assert_eq!(err.sqlstate.as_deref(), Some("57P01"), "{err}");
    assert!(conn.is_broken());
    server.join().unwrap();

    // 8. Non-localized V=FATAL overrides localized S=ERROR when socket drops before ReadyForQuery.
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        let (tag, body) = read_msg(&mut s).unwrap();
        assert_eq!(tag, b'Q');
        assert_eq!(body, b"COMMIT\0");
        send(
            &mut s,
            b'E',
            b"VFATAL\0SERROR\0C40001\0Mcould not serialize\0\0",
        );
        drop(s);
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    let err = conn.commit().unwrap_err();
    assert_eq!(err.code, "store_commit_unknown", "{err}");
    assert!(conn.is_broken());
    server.join().unwrap();

    // 9. Server answers COMMIT with tag COMMIT but ReadyForQuery status is not idle ('T').
    let (port, server) = mock(|mut s| {
        read_startup(&mut s);
        after_auth(&mut s);
        let (tag, body) = read_msg(&mut s).unwrap();
        assert_eq!(tag, b'Q');
        assert_eq!(body, b"COMMIT\0");
        send(&mut s, b'C', b"COMMIT\0");
        ready(&mut s, b'T');
        read_msg(&mut s)
    });
    let mut conn = PgConn::connect_for_test(&config(port)).unwrap();
    let err = conn.commit().unwrap_err();
    assert_eq!(err.code, "store_commit_unknown", "{err}");
    assert_eq!(err.message, "connection did not return to idle at commit");
    assert!(!conn.is_broken());
    drop(conn);
    assert_eq!(server.join().unwrap().map(|m| m.0), Some(b'X'));
}
