#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration test fails by panicking"
)]
use ap::deliver::execute;
use ap::host::{Answer, System};
use serde_json::{Value, json};
use sha2::Digest;
use std::fs::{self, File};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU64, Ordering};

const TARGET: &str = "/usr/local/bin/ap";

fn c(n: u32) -> String {
    format!("{n:040x}")
}
fn h(n: u32) -> String {
    format!("{:040x}", n + 0x100)
}
fn ec(n: u32) -> String {
    format!("{:040x}", n + 0x200)
}
fn oid(kind: &str, key: &str) -> Value {
    json!({
        "object_type": kind,
        "namespace": {"instance": "vps://test", "account": "root"},
        "native_key": key,
    })
}
fn target() -> Value {
    oid("installed_artifact", TARGET)
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", sha2::Sha256::digest(bytes))
}
fn content_bytes(commit: &str, file: &str) -> Vec<u8> {
    format!("{file} at {commit}\n").into_bytes()
}
fn binary_bytes(commit: &str) -> Vec<u8> {
    format!("ap binary of {commit}").into_bytes()
}
fn manifest_for(commit: &str) -> String {
    let mut out = String::new();
    for f in ["AGENTS.md", "skills/a/SKILL.md"] {
        out.push_str(&format!("{}  {f}\n", sha(&content_bytes(commit, f))));
    }
    out
}
fn make_tar(commit: &str) -> Vec<u8> {
    let mut out = vec![];
    for f in ["AGENTS.md", "skills/a/SKILL.md"] {
        let data = content_bytes(commit, f);
        let mut hdr = [0u8; 512];
        hdr[..f.len()].copy_from_slice(f.as_bytes());
        hdr[100..108].copy_from_slice(b"0000644\0");
        hdr[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
        hdr[156] = b'0';
        hdr[257..265].copy_from_slice(b"ustar\x0000");
        hdr[148..156].copy_from_slice(b"        ");
        let sum: u32 = hdr.iter().map(|b| u32::from(*b)).sum();
        hdr[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        out.extend(hdr);
        out.extend(&data);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }
    out.extend([0u8; 1024]);
    out
}
fn scratch_dir(label: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!(
        "ap-deliver-marker-{label}-{}-{n}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&d);
    for sub in [
        "state/r",
        "bin",
        "backup",
        "dst",
        "content-backup",
        "ont-bin",
        "ont-state/ont/v2",
        "units",
    ] {
        fs::create_dir_all(d.join(sub)).unwrap();
    }
    d
}

fn spawn_status(exit: i32, out: &str, err: &str, files: [File; 3]) -> std::io::Result<Child> {
    let [stdin, stdout, stderr] = files;
    Command::new("sh")
        .args([
            "-c",
            "printf '%s' \"$1\"; printf '%s' \"$2\" >&2; exit \"$3\"",
            "sh",
        ])
        .args([out, err, &exit.to_string()])
        .env_clear()
        .stdin(stdin)
        .stdout(stdout)
        .stderr(stderr)
        .spawn()
}

type Hook = Box<dyn Fn(&Path)>;

struct Mock {
    t: PathBuf,
    tip_num: u32,
    backup_seq: u32,
    file: Option<String>,
    tree: Option<String>,
    bytes: Vec<u8>,
    ont: String,
    installs: Vec<Value>,
    reviews: Vec<Value>,
    merges: Vec<Value>,
    closes: Vec<Value>,
    starts: Vec<Value>,
    checks: Vec<(String, String)>,
    launched: Vec<String>,
    marker_on_content_start: Option<Value>,
    marker_mode_on_content_start: Option<u32>,
    install_lock_free_on_ap: Vec<bool>,
    deliver_lock_held_on_ap: Vec<bool>,
    refuse_rollback_check: bool,
    bad_ap_backup_sha: bool,
    bad_content_backup_sha: bool,
    content_exit: i32,
    content_tree_after: Option<Option<String>>,
    ap_exit: i32,
    ap_file_after: Option<Option<String>>,
    content_rb_exit: i32,
    content_rb_tree_after: Option<Option<String>>,
    ap_rb_exit: i32,
    ap_rb_file_after: Option<Option<String>>,
    close_fails: bool,
    timer_mode: bool,
    invocation: Option<String>,
    base_deploy_units: Vec<(String, String)>,
    deploy_units: Vec<(String, String)>,
    systemctl_fails: Vec<String>,
    systemctl_disabled: Vec<String>,
    systemctl_calls: Vec<Vec<String>>,
    on_ap_hook: Option<Hook>,
    on_content_backup_hook: Option<Hook>,
    refuse_rollback_check_for: Option<String>,
}

impl Mock {
    fn new(label: &str) -> Self {
        let t = scratch_dir(label);
        let from = c(0);
        let mut m = Self {
            t,
            tip_num: 1,
            backup_seq: 0,
            file: Some(from.clone()),
            tree: Some(from.clone()),
            bytes: binary_bytes(&from),
            ont: ec(0),
            installs: vec![],
            reviews: vec![],
            merges: vec![],
            closes: vec![],
            starts: vec![],
            checks: vec![],
            launched: vec![],
            marker_on_content_start: None,
            marker_mode_on_content_start: None,
            install_lock_free_on_ap: vec![],
            deliver_lock_held_on_ap: vec![],
            refuse_rollback_check: false,
            bad_ap_backup_sha: false,
            bad_content_backup_sha: false,
            content_exit: 0,
            content_tree_after: Some(Some(c(1))),
            ap_exit: 0,
            ap_file_after: Some(Some(c(1))),
            content_rb_exit: 0,
            content_rb_tree_after: Some(Some(c(0))),
            ap_rb_exit: 0,
            ap_rb_file_after: Some(Some(c(0))),
            close_fails: false,
            timer_mode: false,
            invocation: None,
            base_deploy_units: vec![],
            deploy_units: vec![],
            systemctl_fails: vec![],
            systemctl_disabled: vec![],
            systemctl_calls: vec![],
            on_ap_hook: None,
            on_content_backup_hook: None,
            refuse_rollback_check_for: None,
        };
        m.write_live_pair(&from);
        let report_path = m.p("report.md");
        let report_bytes = b"Verdict: accept\n";
        fs::write(&report_path, report_bytes).unwrap();
        let report_sha = sha(report_bytes);
        m.reviews.push(json!({
            "id": oid("unit_review", "rv-1"),
            "head": {"fields": {
                "kind": {"value": "packet"},
                "repository": {"value": "o/r"},
                "head": {"value": h(1)},
                "verdict": {"value": "accept"},
                "status": {"value": "closed"},
                "report": {"value": report_path},
                "report_sha256": {"value": report_sha},
            }}
        }));
        m
    }
    fn p(&self, rel: &str) -> String {
        self.t.join(rel).to_str().unwrap().to_owned()
    }
    fn write_live_pair(&self, commit: &str) {
        fs::write(self.t.join("bin/ap"), binary_bytes(commit)).unwrap();
        for f in ["AGENTS.md", "skills/a/SKILL.md"] {
            let full = self.t.join("dst").join(f);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(&full, content_bytes(commit, f)).unwrap();
        }
    }
    fn write_ap_backup(&self, commit: &str) -> (String, String) {
        let bytes = binary_bytes(commit);
        let s = sha(&bytes);
        let path = self.p(&format!("backup/ap.before-{}", &s[..7]));
        fs::write(&path, &bytes).unwrap();
        (path, s)
    }
    fn write_content_backup(&self, commit: &str, name: &str) -> (String, String) {
        let path = self.p(&format!("content-backup/{name}"));
        let bytes = make_tar(commit);
        let s = sha(&bytes);
        fs::write(&path, &bytes).unwrap();
        fs::write(format!("{path}.sha256"), format!("{s}  {name}\n")).unwrap();
        fs::write(format!("{path}.paths"), "AGENTS.md\nskills/a\n").unwrap();
        (path, s)
    }
    fn request(&self) -> Value {
        let mut r = json!({
            "repository": "o/r",
            "url": self.p("origin.git"),
            "state": self.p("state"),
            "build_lock": self.p("build.lock"),
        });
        if !self.timer_mode {
            r["by"] = json!("session-1");
            r["reason"] = json!("test");
        }
        r
    }
    fn marker_path(&self) -> PathBuf {
        self.t.join("state/deploy-state.json")
    }
    fn read_marker(&self) -> Option<Value> {
        fs::read(self.marker_path())
            .ok()
            .map(|b| serde_json::from_slice(&b).unwrap())
    }
    fn read_last_bytes(&self) -> Option<Vec<u8>> {
        fs::read(self.t.join("state/last.json")).ok()
    }
    fn read_last(&self) -> Option<Value> {
        self.read_last_bytes()
            .map(|b| serde_json::from_slice(&b).unwrap())
    }
    fn run(&mut self) -> (Value, u8) {
        let r = self.request();
        execute(self, &r)
    }
    fn lock_is_free(&self, path: &str) -> bool {
        let f = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .unwrap();
        rustix::fs::flock(&f, rustix::fs::FlockOperation::NonBlockingLockExclusive).is_ok()
    }
    fn text(ok: bool, s: &str) -> Answer {
        Ok(ap::host::Reply {
            success: ok,
            exit: Some(if ok { 0 } else { 1 }),
            stdout: s.as_bytes().to_vec(),
            bytes: s.as_bytes().to_vec(),
        })
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.t);
    }
}

impl System for Mock {
    fn call(&mut self, program: &str, a: &[String], body: &Value, _ms: u64) -> Answer {
        if program == "bash" && a.len() == 3 && a[1] == "rollback-check" {
            self.checks.push((a[0].clone(), a[2].clone()));
            let refused_path = self
                .refuse_rollback_check_for
                .as_deref()
                .is_some_and(|p| p == a[2]);
            let ok = !self.refuse_rollback_check
                && !refused_path
                && Path::new(&format!("{}.sha256", a[2])).is_file()
                && Path::new(&format!("{}.paths", a[2])).is_file();
            return Self::text(ok, "");
        }
        if program == self.p("ont-bin/ont") {
            return Self::text(true, &format!("ont 0.1.0 {}\n", self.ont));
        }
        if program == self.p("bin/ap") {
            return match &self.file {
                Some(f) => Self::text(true, &format!("ap 0.1.0 {f}\n")),
                None => Self::text(false, ""),
            };
        }
        match program {
            "df" => Self::text(true, "Avail\n50000M\n"),
            "flock" => Self::text(true, ""),
            "git" | "/usr/bin/env" => {
                let mut words: Vec<&str> = a.iter().map(String::as_str).collect();
                if program == "/usr/bin/env"
                    && let Some(pos) = words.iter().position(|w| *w == "git")
                {
                    words.drain(..=pos);
                }
                if words.first() == Some(&"-C") && words.len() >= 2 {
                    words.drain(..2);
                }
                if words.first() == Some(&"--no-replace-objects") {
                    words.remove(0);
                }
                match words.as_slice() {
                    ["init", ..] | ["fetch", ..] | ["checkout", ..] => Self::text(true, ""),
                    ["rev-parse", "--verify", "refs/remotes/origin/main^{commit}"] => {
                        Self::text(true, &format!("{}\n", c(self.tip_num)))
                    }
                    ["rev-parse", "--git-path", "objects"] => {
                        Self::text(true, &format!("{}\n", self.p("state/r/objects")))
                    }
                    ["rev-parse", a, b] if a.ends_with("^{tree}") && b.ends_with("^{tree}") => {
                        let t = format!("{:040x}", 0x999u32);
                        Self::text(true, &format!("{t}\n{t}\n"))
                    }
                    ["merge-base", a, _b] => {
                        let clean = a.strip_suffix("^{commit}").unwrap_or(a);
                        Self::text(true, &format!("{clean}\n"))
                    }
                    ["ls-tree", _, "--", "engine"] => {
                        Self::text(true, &format!("040000 tree {}\tengine\n", ec(0)))
                    }
                    ["ls-tree", _, "--", "deploy/roles.json"] => Self::text(true, ""),
                    ["ls-tree", commit, "deploy/"] => {
                        let list = if *commit == c(0) {
                            &self.base_deploy_units
                        } else if *commit == c(1) {
                            &self.deploy_units
                        } else {
                            &[][..]
                        };
                        if !list.is_empty() {
                            let blob_id = if *commit == c(0) { 0xabdu32 } else { 0xabcu32 };
                            let mut out = String::new();
                            for (name, _) in list {
                                out.push_str(&format!(
                                    "100644 blob {blob_id:040x}\tdeploy/{name}\n"
                                ));
                            }
                            Self::text(true, &out)
                        } else {
                            Self::text(true, "")
                        }
                    }
                    ["ls-tree", commit, path] if path.starts_with("deploy/") => {
                        let name = path.strip_prefix("deploy/").unwrap();
                        if *commit == c(0) && self.base_deploy_units.iter().any(|(n, _)| n == name)
                        {
                            Self::text(true, &format!("100644 blob {:040x}\t{path}\n", 0xabdu32))
                        } else {
                            Self::text(true, "")
                        }
                    }
                    ["ls-tree", _, "--", ..] => Self::text(true, ""),
                    ["show", spec] => {
                        if let Some((commit, path)) = spec.split_once(':') {
                            if let Some(name) = path.strip_prefix("deploy/") {
                                let list = if commit == c(0) {
                                    &self.base_deploy_units
                                } else if commit == c(1) {
                                    &self.deploy_units
                                } else {
                                    &[][..]
                                };
                                if let Some((_, body)) = list.iter().find(|(n, _)| n == name) {
                                    return Self::text(true, body);
                                }
                            }
                            match path {
                                "content/SHA256SUMS" => {
                                    if commit == c(0) || commit == c(1) || commit == c(2) {
                                        Self::text(true, &manifest_for(commit))
                                    } else {
                                        Self::text(false, "")
                                    }
                                }
                                "ontology/work.schema.json" => Self::text(true, r#"{"version":8}"#),
                                _ => Self::text(false, ""),
                            }
                        } else {
                            Self::text(false, "")
                        }
                    }
                    ["rev-list", "--first-parent", base, "--", path] => {
                        if *base == c(0)
                            && let Some(name) = path.strip_prefix("deploy/")
                            && self.base_deploy_units.iter().any(|(n, _)| n == name)
                        {
                            Self::text(true, &format!("{}\n", c(0)))
                        } else {
                            Self::text(true, "")
                        }
                    }
                    ["rev-list", "--first-parent", "--parents", _range] => Self::text(
                        true,
                        &format!(
                            "{} {} {}\n",
                            c(self.tip_num),
                            c(self.tip_num - 1),
                            h(self.tip_num)
                        ),
                    ),
                    ["rev-list", "--first-parent", _range] => {
                        Self::text(true, &format!("{}\n", c(self.tip_num)))
                    }
                    ["rev-list", "--parents", "-n", "1", commit] => {
                        let clean = commit.strip_suffix("^{commit}").unwrap_or(commit);
                        if clean == c(1) {
                            Self::text(true, &format!("{} {} {}\n", c(1), c(0), h(1)))
                        } else if clean == c(2) {
                            Self::text(true, &format!("{} {} {}\n", c(2), c(1), h(2)))
                        } else {
                            Self::text(false, "")
                        }
                    }
                    _ => Self::text(true, ""),
                }
            }
            "systemctl" => {
                self.systemctl_calls.push(a.to_vec());
                let joined = a.join(" ");
                if self.systemctl_fails.iter().any(|f| f == &joined) {
                    Self::text(false, "")
                } else if a.first().map(String::as_str) == Some("is-enabled") {
                    if self
                        .systemctl_disabled
                        .iter()
                        .any(|n| a.get(1).is_some_and(|x| x == n))
                    {
                        Self::text(false, "disabled\n")
                    } else {
                        Self::text(true, "enabled\n")
                    }
                } else {
                    Self::text(true, "")
                }
            }
            "ont" => {
                if a == ["index", "--source", "installed_binaries"] {
                    return Self::text(
                        true,
                        &json!({"status": "ok", "result": {"sources": [{"status": "ok"}]}})
                            .to_string(),
                    );
                }
                if a == ["search"] {
                    let kind = body["object_type"].as_str().unwrap_or("");
                    let objs = match kind {
                        "install" => {
                            let want_status = body["where"]["all"].as_array().and_then(|all| {
                                all.iter().find_map(|x| {
                                    (x["eq"][0] == "status").then(|| x["eq"][1].as_str().unwrap())
                                })
                            });
                            let want_commit = body["where"]["all"].as_array().and_then(|all| {
                                all.iter().find_map(|x| {
                                    (x["eq"][0] == "commit").then(|| x["eq"][1].as_str().unwrap())
                                })
                            });
                            self.installs
                                .iter()
                                .filter(|o| {
                                    let f = &o["head"]["fields"];
                                    want_status.is_none_or(|s| f["status"]["value"] == s)
                                        && want_commit.is_none_or(|c| f["commit"]["value"] == c)
                                })
                                .cloned()
                                .collect::<Vec<_>>()
                        }
                        "review" | "unit_review" => {
                            let want_head = body["where"]["all"].as_array().and_then(|all| {
                                all.iter().find_map(|x| {
                                    (x["eq"][0] == "head").then(|| x["eq"][1].as_str().unwrap())
                                })
                            });
                            self.reviews
                                .iter()
                                .filter(|o| {
                                    want_head
                                        .is_none_or(|hd| o["head"]["fields"]["head"]["value"] == hd)
                                })
                                .cloned()
                                .collect::<Vec<_>>()
                        }
                        "merge" => self.merges.clone(),
                        _ => vec![],
                    };
                    return Self::text(
                        true,
                        &json!({
                            "status": "ok",
                            "schema": {"work": {"version": 8}},
                            "result": {"basis": {"qualified": true}, "objects": objs}
                        })
                        .to_string(),
                    );
                }
                if a.first().map(String::as_str) == Some("action") {
                    let action = body["action_type"].as_str().unwrap_or("");
                    let req = body["request_id"].as_str().unwrap_or("");
                    match action {
                        "start_install" => {
                            let id = oid("install", &format!("act-{req}"));
                            self.starts.push(body.clone());
                            self.installs.push(json!({
                                "id": id,
                                "head": {"fields": {
                                    "target": {"value": body["parameters"]["target"]},
                                    "host": {"value": body["parameters"]["host"]},
                                    "kind": {"value": body["parameters"]["kind"]},
                                    "commit": {"value": body["parameters"]["commit"]},
                                    "attempt": {"value": body["parameters"]["attempt"]},
                                    "from": {"value": body["parameters"]["from"]},
                                    "from_sha256": {"value": body["parameters"]["from_sha256"]},
                                    "status": {"value": "running"},
                                    "started_at": {"value": "2026-12-21T00:00:00Z"},
                                }}
                            }));
                            return Self::text(
                                true,
                                &json!({
                                    "status": "ok",
                                    "result": {
                                        "outcome": "applied",
                                        "edits": [{"change": "initial", "id": id}]
                                    }
                                })
                                .to_string(),
                            );
                        }
                        "close_install" => {
                            self.closes.push(body.clone());
                            if self.close_fails {
                                return Self::text(
                                    true,
                                    &json!({"status": "error", "code": "io_error"}).to_string(),
                                );
                            }
                            let id = &body["parameters"]["install"];
                            if let Some(obj) = self.installs.iter_mut().find(|o| &o["id"] == id) {
                                obj["head"]["fields"]["status"]["value"] = json!("closed");
                                obj["head"]["fields"]["outcome"] =
                                    json!({"value": body["parameters"]["outcome"]});
                            }
                            return Self::text(
                                true,
                                &json!({
                                    "status": "ok",
                                    "result": {"outcome": "applied", "edits": []}
                                })
                                .to_string(),
                            );
                        }
                        _ => {}
                    }
                }
                Self::text(true, r#"{"status":"ok","result":{"outcome":"applied"}}"#)
            }
            _ => Self::text(true, ""),
        }
    }

    fn path_exists(&self, path: &str) -> bool {
        Path::new(path).exists()
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if path == self.p("bin/ap") {
            return Ok(self.bytes.clone());
        }
        if let Some(rel) = path.strip_prefix(&format!("{}/", self.p("dst"))) {
            return match &self.tree {
                Some(t) => Ok(content_bytes(t, rel)),
                None => Ok(b"half-swapped".to_vec()),
            };
        }
        fs::read(path)
    }

    fn environment(&self) -> Vec<(String, String)> {
        let mut env = vec![
            ("AP_INSTALL_DIR".into(), self.p("bin")),
            ("AP_BACKUP_DIR".into(), self.p("backup")),
            ("AP_CONTENT_DST".into(), self.p("dst")),
            ("AP_CONTENT_BACKUP_DIR".into(), self.p("content-backup")),
            ("AP_UNIT_DIR".into(), self.p("units")),
            ("ONT_INSTALL_BIN_DIR".into(), self.p("ont-bin")),
            ("ONT_INSTALL_STATE_DIR".into(), self.p("ont-state")),
            ("ONT_STORE_DIR".into(), self.p("ont-state/ont/v2")),
            ("AP_DELIVER_LOCK".into(), self.p("deliver.lock")),
            ("AP_INSTALL_LOCK".into(), self.p("install.lock")),
        ];
        if let Some(inv) = &self.invocation {
            env.push(("INVOCATION_ID".into(), inv.clone()));
        }
        env
    }

    fn launch(
        &mut self,
        argv: &[String],
        _env: &[(String, String)],
        _cwd: &str,
        files: [File; 3],
    ) -> std::io::Result<Child> {
        let script = if argv[1].ends_with("/scripts/install-ap.sh") {
            "ap"
        } else {
            "content"
        };
        let sub = argv[2].as_str();
        let name = match sub {
            "backup" => format!("{script}-backup"),
            "rollback" => format!("{script}-rollback"),
            _ => script.to_owned(),
        };
        self.launched.push(name.clone());

        if script == "ap" {
            // Check lock handoff: parent MUST hold AP_DELIVER_LOCK and MUST NOT hold AP_INSTALL_LOCK.
            self.deliver_lock_held_on_ap
                .push(!self.lock_is_free(&self.p("deliver.lock")));
            self.install_lock_free_on_ap
                .push(self.lock_is_free(&self.p("install.lock")));
        }

        match name.as_str() {
            "ap-backup" => {
                let s = sha(&self.bytes);
                let path = self.p(&format!("backup/ap.before-{}", &s[..7]));
                fs::write(&path, &self.bytes).unwrap();
                let printed_sha = if self.bad_ap_backup_sha {
                    "0".repeat(64)
                } else {
                    s
                };
                spawn_status(
                    0,
                    &format!("backup={path}\nsha256={printed_sha}\n"),
                    "",
                    files,
                )
            }
            "content-backup" => {
                let from = self.tree.clone().unwrap_or_else(|| c(0));
                self.backup_seq += 1;
                let tar_name = format!("agents-before-20261221T000000Z-{}.tar", self.backup_seq);
                let (path, s) = self.write_content_backup(&from, &tar_name);
                let printed_sha = if self.bad_content_backup_sha {
                    "f".repeat(64)
                } else {
                    s
                };
                if let Some(hook) = &self.on_content_backup_hook {
                    hook(&self.t);
                }
                spawn_status(
                    0,
                    &format!("backup={path}\nsha256={printed_sha}\n"),
                    "",
                    files,
                )
            }
            "content" => {
                self.marker_on_content_start = self.read_marker();
                self.marker_mode_on_content_start = fs::metadata(self.marker_path())
                    .ok()
                    .map(|m| m.mode() & 0o777);
                if let Some(t) = self.content_tree_after.clone() {
                    self.tree = t.clone();
                    if let Some(commit) = t {
                        for f in ["AGENTS.md", "skills/a/SKILL.md"] {
                            fs::write(self.t.join("dst").join(f), content_bytes(&commit, f))
                                .unwrap();
                        }
                    }
                }
                spawn_status(self.content_exit, "", "", files)
            }
            "ap" => {
                if let Some(f) = self.ap_file_after.clone() {
                    self.file = f.clone();
                    self.bytes = binary_bytes(f.as_deref().unwrap_or("none"));
                    fs::write(self.t.join("bin/ap"), &self.bytes).unwrap();
                }
                if let Some(hook) = &self.on_ap_hook {
                    hook(&self.t);
                }
                spawn_status(self.ap_exit, "", "", files)
            }
            "content-rollback" => {
                if self.content_rb_exit == 0
                    && let Some(t) = self.content_rb_tree_after.clone()
                {
                    self.tree = t.clone();
                    if let Some(commit) = t {
                        for f in ["AGENTS.md", "skills/a/SKILL.md"] {
                            fs::write(self.t.join("dst").join(f), content_bytes(&commit, f))
                                .unwrap();
                        }
                    }
                }
                spawn_status(self.content_rb_exit, "", "", files)
            }
            "ap-rollback" => {
                if self.ap_rb_exit == 0
                    && let Some(f) = self.ap_rb_file_after.clone()
                {
                    self.file = f.clone();
                    self.bytes = binary_bytes(f.as_deref().unwrap_or("none"));
                    fs::write(self.t.join("bin/ap"), &self.bytes).unwrap();
                }
                spawn_status(self.ap_rb_exit, "", "", files)
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn four_stage_rollout_lock_handoff_and_committed_marker() {
    let mut m = Mock::new("four-stage");
    let (v, exit) = m.run();
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["end"], "installed", "{v}");
    // 4-stage order: ap-backup -> content-backup -> content -> ap (content FIRST, binary LAST).
    assert_eq!(m.launched, ["ap-backup", "content-backup", "content", "ap"]);
    // rollback-check ran before content mutation.
    assert!(!m.checks.is_empty());
    // Lock handoff: parent held AP_DELIVER_LOCK and NEVER held AP_INSTALL_LOCK when invoking install-ap.sh.
    assert_eq!(m.deliver_lock_held_on_ap, [true, true]);
    assert_eq!(m.install_lock_free_on_ap, [true, true]);
    // deploy-state.json was staging (mode 0600) when content swap started.
    let staging = m.marker_on_content_start.as_ref().unwrap();
    assert_eq!(staging["schema"], 1);
    assert_eq!(staging["install_id"], format!("act-ap.{}.1", c(1)));
    assert_eq!(staging["state"], "staging");
    assert_eq!(staging["from_commit"], c(0));
    assert_eq!(staging["target_commit"], c(1));
    assert_eq!(m.marker_mode_on_content_start, Some(0o600));
    // Final deploy-state.json is committed (mode 0600) with all required fields.
    let final_m = m.read_marker().unwrap();
    assert_eq!(fs::metadata(m.marker_path()).unwrap().mode() & 0o777, 0o600);
    assert_eq!(final_m["schema"], 1);
    assert_eq!(final_m["install_id"], format!("act-ap.{}.1", c(1)));
    assert_eq!(final_m["state"], "committed");
    assert_eq!(final_m["from_commit"], c(0));
    assert_eq!(final_m["target_commit"], c(1));
    assert!(final_m["started_at"].is_string());
    assert!(final_m["ap_backup_path"].is_string());
    assert_eq!(final_m["ap_backup_sha256"].as_str().unwrap().len(), 64);
    assert!(final_m["content_backup_path"].is_string());
    assert_eq!(final_m["content_backup_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(final_m["rollback_binary"], final_m["ap_backup_path"]);
    assert_eq!(final_m["rollback_content"], final_m["content_backup_path"]);
    // close_install carries request_id=<install_id>.close, outcome=installed, to=target_commit, and both handles.
    assert_eq!(
        m.closes[0]["request_id"],
        format!("act-ap.{}.1.close", c(1))
    );
    let close = &m.closes[0]["parameters"];
    assert_eq!(close["outcome"], "installed");
    assert_eq!(close["to"], c(1));
    assert_eq!(close["rollback_binary"], final_m["ap_backup_path"]);
    assert_eq!(close["rollback_content"], final_m["content_backup_path"]);
}

#[test]
fn aborts_before_mutation_when_rollback_check_or_backup_sha_fails() {
    // 1. rollback-check failure
    let mut m = Mock::new("rbcheck-abort");
    m.refuse_rollback_check = true;
    let (v, exit) = m.run();
    assert_eq!(
        (v["end"].as_str(), v["code"].as_str(), exit),
        (Some("not_started"), Some("rollback_check_failed"), 3),
        "{v}"
    );
    assert_eq!(m.launched, ["ap-backup", "content-backup"]);
    assert!(
        m.read_marker().is_none(),
        "staging marker must not be written"
    );
    assert_eq!(m.file.as_deref(), Some(c(0).as_str()));
    assert_eq!(m.tree.as_deref(), Some(c(0).as_str()));

    // 2. ap backup SHA-256 mismatch
    let mut m = Mock::new("ap-sha-abort");
    m.bad_ap_backup_sha = true;
    let (v, exit) = m.run();
    assert_eq!(
        (v["end"].as_str(), v["code"].as_str(), exit),
        (Some("not_started"), Some("ap_backup_sha256_mismatch"), 3),
        "{v}"
    );
    assert_eq!(m.launched, ["ap-backup"]);
    assert!(m.read_marker().is_none());

    // 3. content backup SHA-256 mismatch
    let mut m = Mock::new("cnt-sha-abort");
    m.bad_content_backup_sha = true;
    let (v, exit) = m.run();
    assert_eq!(
        (v["end"].as_str(), v["code"].as_str(), exit),
        (
            Some("not_started"),
            Some("content_backup_sha256_mismatch"),
            3
        ),
        "{v}"
    );
    assert_eq!(m.launched, ["ap-backup", "content-backup"]);
    assert!(m.read_marker().is_none());
}

#[test]
fn w1_orphan_backups_cleaned_before_rollout() {
    let mut m = Mock::new("w1-orphan");
    let ap_tmp = m.t.join("backup/.ap.backup.orphan");
    let meta_dir = m.t.join("content-backup/.meta-orphan");
    let incomplete_tar =
        m.t.join("content-backup/agents-before-20261220T000000Z-9.tar");
    let complete_tar =
        m.t.join("content-backup/agents-before-20261220T000001Z-9.tar");
    fs::write(&ap_tmp, b"tmp").unwrap();
    fs::create_dir_all(&meta_dir).unwrap();
    fs::write(meta_dir.join("x"), b"meta").unwrap();
    fs::write(&incomplete_tar, b"partial").unwrap();
    fs::write(&complete_tar, make_tar(&c(0))).unwrap();
    fs::write(format!("{}.sha256", complete_tar.display()), "0".repeat(64)).unwrap();
    fs::write(format!("{}.paths", complete_tar.display()), "AGENTS.md\n").unwrap();

    let (v, exit) = m.run();
    assert_eq!(exit, 0, "{v}");
    assert!(!ap_tmp.exists());
    assert!(!meta_dir.exists());
    assert!(!incomplete_tar.exists());
    assert!(complete_tar.exists(), "complete backup bundle must stay");
}

#[test]
fn w2_and_w4_staging_not_at_target_verifies_bundle_restores_and_closes() {
    let mut m = Mock::new("w2-restore");
    let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
    let (cnt_bk, cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-7.tar");
    // Simulate mid-swap crash: content half-swapped, ap still at c(0).
    m.tree = None;
    let id_key = format!("act-ap.{}.1", c(1));
    let id = oid("install", &id_key);
    m.installs.push(json!({
        "id": id,
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": ap_sha},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": id_key,
            "state": "staging",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-21T00:00:00Z",
            "rollback_binary": ap_bk,
            "rollback_content": cnt_bk,
            "ap_backup_path": ap_bk,
            "ap_backup_sha256": ap_sha,
            "content_backup_path": cnt_bk,
            "content_backup_sha256": cnt_sha,
        })
        .to_string(),
    )
    .unwrap();

    // Timer run: W2 restores c(0) -> W4 writes rolled_back -> closes failed_restored -> limits suppress auto-retry.
    m.timer_mode = true;
    let (v, exit) = m.run();
    assert_eq!(exit, 3, "{v}");
    assert_eq!(v["code"], "suppressed", "{v}");
    assert_eq!(m.launched, ["content-rollback"]);
    assert_eq!(m.closes[0]["request_id"], format!("{id_key}.close"));
    let close = &m.closes[0]["parameters"];
    assert_eq!(close["outcome"], "failed_restored");
    assert_eq!(close["to"], c(0));
    assert_eq!(close["rollback_binary"], ap_bk);
    assert_eq!(close["rollback_content"], cnt_bk);
    assert_eq!(m.read_marker().unwrap()["state"], "rolled_back");
    assert_eq!(fs::metadata(m.marker_path()).unwrap().mode() & 0o777, 0o600);
}

#[test]
fn w3a_staging_at_target_commits_with_zero_rollback_and_closes() {
    let mut m = Mock::new("w3a-commit");
    let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
    let (cnt_bk, cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-8.tar");
    // Host already at target c(1), marker still staging, store still running.
    m.file = Some(c(1));
    m.tree = Some(c(1));
    m.bytes = binary_bytes(&c(1));
    m.write_live_pair(&c(1));
    let id_key = format!("act-ap.{}.1", c(1));
    let id = oid("install", &id_key);
    m.installs.push(json!({
        "id": id,
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": ap_sha},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": id_key,
            "state": "staging",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-21T00:00:00Z",
            "rollback_binary": ap_bk,
            "rollback_content": cnt_bk,
            "ap_backup_path": ap_bk,
            "ap_backup_sha256": ap_sha,
            "content_backup_path": cnt_bk,
            "content_backup_sha256": cnt_sha,
        })
        .to_string(),
    )
    .unwrap();

    let (v, exit) = m.run();
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["end"], "current", "{v}");
    assert!(
        m.launched.is_empty(),
        "must perform zero unnecessary rollback: {:?}",
        m.launched
    );
    assert_eq!(m.read_marker().unwrap()["state"], "committed");
    assert_eq!(m.closes[0]["request_id"], format!("{id_key}.close"));
    let close = &m.closes[0]["parameters"];
    assert_eq!(close["outcome"], "installed");
    assert_eq!(close["to"], c(1));
    assert_eq!(close["rollback_binary"], ap_bk);
    assert_eq!(close["rollback_content"], cnt_bk);
}

#[test]
fn w3b_terminal_marker_reconciles_running_install_idempotently() {
    for (state, want_outcome, want_to, want_exit) in [
        ("committed", "installed", c(1), 0),
        ("rolled_back", "failed_restored", c(0), 0),
        ("rollback_failed", "failed", "neither".to_owned(), 4),
    ] {
        let mut m = Mock::new(&format!("w3b-{state}"));
        let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
        let (cnt_bk, cnt_sha) =
            m.write_content_backup(&c(0), "agents-before-20261221T000000Z-5.tar");
        if state == "committed" {
            m.file = Some(c(1));
            m.tree = Some(c(1));
            m.write_live_pair(&c(1));
        }
        let id_key = format!("act-ap.{}.1", c(1));
        let id = oid("install", &id_key);
        m.installs.push(json!({
            "id": id,
            "head": {"fields": {
                "target": {"value": target()},
                "host": {"value": oid("host", "local")},
                "kind": {"value": "forward"},
                "commit": {"value": c(1)},
                "attempt": {"value": 1},
                "from": {"value": c(0)},
                "from_sha256": {"value": ap_sha},
                "status": {"value": "running"},
                "started_at": {"value": "2026-12-21T00:00:00Z"},
            }}
        }));
        fs::write(
            m.marker_path(),
            json!({
                "schema": 1,
                "install_id": id_key,
                "state": state,
                "from_commit": c(0),
                "target_commit": c(1),
                "started_at": "2026-12-21T00:00:00Z",
                "rollback_binary": ap_bk,
                "rollback_content": cnt_bk,
                "ap_backup_path": ap_bk,
                "ap_backup_sha256": ap_sha,
                "content_backup_path": cnt_bk,
                "content_backup_sha256": cnt_sha,
            })
            .to_string(),
        )
        .unwrap();

        let (v, exit) = m.run();
        assert_eq!(exit, want_exit, "state={state} v={v}");
        let close = &m.closes[0]["parameters"];
        assert_eq!(close["outcome"], want_outcome, "state={state}");
        assert_eq!(close["to"], want_to, "state={state}");
        assert_eq!(close["rollback_binary"], ap_bk, "state={state}");
        assert_eq!(close["rollback_content"], cnt_bk, "state={state}");
        assert_eq!(m.closes[0]["request_id"], format!("{id_key}.close"));
    }
}

#[test]
fn w4_rollback_failed_sends_neither_and_halts_subsequent_rollouts() {
    let mut m = Mock::new("w4-halt");
    m.content_exit = 1;
    m.content_tree_after = Some(None);
    m.content_rb_exit = 1;
    m.content_rb_tree_after = None;
    let (v, exit) = m.run();
    assert_eq!(exit, 4, "{v}");
    assert_eq!(v["outcome"], "failed", "{v}");
    assert_eq!(v["to"], "neither", "{v}");
    let close = &m.closes[0]["parameters"];
    assert_eq!(close["outcome"], "failed");
    assert_eq!(
        close["to"], "neither",
        "must NEVER send from_commit on rollback_failed"
    );
    assert!(close["rollback_binary"].is_string());
    assert!(close["rollback_content"].is_string());
    assert_eq!(m.read_marker().unwrap()["state"], "rollback_failed");

    // Subsequent automatic (timer) rollout MUST halt with zero installers launched.
    m.launched.clear();
    m.timer_mode = true;
    let (v2, exit2) = m.run();
    assert_eq!(exit2, 4, "{v2}");
    assert_eq!(v2["end"], "failed", "{v2}");
    assert_eq!(v2["code"], "rollback_failed", "{v2}");
    assert!(
        m.launched.is_empty(),
        "auto-rollout must halt on rollback_failed"
    );

    // Subsequent manual rollout also stays halted until marker is repaired.
    m.launched.clear();
    m.timer_mode = false;
    let (v3, exit3) = m.run();
    assert_eq!(exit3, 4, "{v3}");
    assert_eq!(v3["code"], "rollback_failed", "{v3}");
    assert!(m.launched.is_empty());
}

#[test]
fn w5_old_ap_downgrade_reconciles_stale_marker_and_corrupt_marker_fails_closed() {
    // Stale committed marker while host was downgraded to from_commit -> reconciles to rolled_back.
    let mut m = Mock::new("w5-downgrade");
    let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
    let (cnt_bk, cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-2.tar");
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": "old-1",
            "state": "committed",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-21T00:00:00Z",
            "rollback_binary": ap_bk,
            "rollback_content": cnt_bk,
            "ap_backup_path": ap_bk,
            "ap_backup_sha256": ap_sha,
            "content_backup_path": cnt_bk,
            "content_backup_sha256": cnt_sha,
        })
        .to_string(),
    )
    .unwrap();
    // Run against live pair at c(0); stop before mutating by refusing fetch/review? Even easier:
    // keep target already at c(1) for the opposite direction, and for downgrade check timer with
    // no accepting review!
    m.reviews.clear();
    let (v, exit) = m.run();
    assert_eq!(exit, 2, "{v}");
    assert_eq!(v["code"], "not_accepted", "{v}");
    assert_eq!(m.read_marker().unwrap()["state"], "rolled_back");

    // Stale rolled_back marker while host is actually at target_commit -> reconciles to committed.
    let mut m = Mock::new("w5-upgrade");
    let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
    let (cnt_bk, cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-3.tar");
    m.file = Some(c(1));
    m.tree = Some(c(1));
    m.write_live_pair(&c(1));
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": "old-2",
            "state": "rolled_back",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-21T00:00:00Z",
            "rollback_binary": ap_bk,
            "rollback_content": cnt_bk,
            "ap_backup_path": ap_bk,
            "ap_backup_sha256": ap_sha,
            "content_backup_path": cnt_bk,
            "content_backup_sha256": cnt_sha,
        })
        .to_string(),
    )
    .unwrap();
    let (v, exit) = m.run();
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["end"], "current", "{v}");
    assert_eq!(m.read_marker().unwrap()["state"], "committed");

    // Corrupt deploy-state.json fails closed with deploy_state_unreadable.
    let mut m = Mock::new("w5-corrupt");
    fs::write(m.marker_path(), "{corrupt").unwrap();
    let (v, exit) = m.run();
    assert_eq!(exit, 2, "{v}");
    assert_eq!(v["code"], "deploy_state_unreadable", "{v}");
    assert!(m.launched.is_empty());

    // Non-string (legacy object) install_id fails closed with deploy_state_unreadable.
    let mut m = Mock::new("w5-obj-id");
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": oid("install", "act-ap.obj.1"),
            "state": "staging",
            "from_commit": c(0),
            "target_commit": c(1),
        })
        .to_string(),
    )
    .unwrap();
    let (v, exit) = m.run();
    assert_eq!(exit, 2, "{v}");
    assert_eq!(v["code"], "deploy_state_unreadable", "{v}");
    assert!(m.launched.is_empty());
}

#[test]
fn w1_pre_staging_crash_with_running_install_cleans_orphan_tarballs_and_closes() {
    let mut m = Mock::new("w1-running");
    let ap_tmp = m.t.join("backup/.ap.backup.orphan");
    let meta_dir = m.t.join("content-backup/.meta-orphan");
    fs::write(&ap_tmp, b"tmp").unwrap();
    fs::create_dir_all(&meta_dir).unwrap();
    fs::write(meta_dir.join("x"), b"meta").unwrap();
    // Complete tarball created BEFORE started_at must stay.
    let (old_tar, _) = m.write_content_backup(&c(0), "agents-before-20261220T235959Z-1.tar");
    fs::write(format!("{old_tar}.owned-before"), "AGENTS.md\n").unwrap();
    fs::write(
        format!("{old_tar}.owned-before.sha256"),
        format!(
            "{}  agents-before-20261220T235959Z-1.tar.owned-before\n",
            sha(b"AGENTS.md\n")
        ),
    )
    .unwrap();
    // Complete tarball created AFTER started_at by the crashed backup must be cleaned.
    let (orphan_tar, _) = m.write_content_backup(&c(0), "agents-before-20261221T000005Z-2.tar");
    fs::write(format!("{orphan_tar}.owned-before"), "AGENTS.md\n").unwrap();
    fs::write(
        format!("{orphan_tar}.owned-before.sha256"),
        format!(
            "{}  agents-before-20261221T000005Z-2.tar.owned-before\n",
            sha(b"AGENTS.md\n")
        ),
    )
    .unwrap();

    let id_key = format!("act-ap.{}.1", c(1));
    let id = oid("install", &id_key);
    let ap_sha = sha(&binary_bytes(&c(0)));
    m.installs.push(json!({
        "id": id,
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": ap_sha},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));

    let (v, exit) = m.run();
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["end"], "installed", "{v}");
    assert!(!ap_tmp.exists());
    assert!(!meta_dir.exists());
    assert!(!Path::new(&orphan_tar).exists());
    assert!(!Path::new(&format!("{orphan_tar}.owned-before")).exists());
    assert!(!Path::new(&format!("{orphan_tar}.owned-before.sha256")).exists());
    assert!(
        Path::new(&old_tar).exists(),
        "older backup bundle must stay"
    );
    assert_eq!(m.closes[0]["request_id"], format!("{id_key}.close"));
    assert_eq!(m.closes[0]["parameters"]["outcome"], "not_started");
    assert_eq!(m.closes[0]["parameters"]["to"], c(0));
    assert_eq!(m.closes[0]["parameters"]["code"], "dead_call");
    assert_eq!(
        v["closed"],
        json!({"install": id, "outcome": "not_started"})
    );
}

#[test]
fn w2_and_live_rollback_always_run_content_rollback_even_when_tree_at_from() {
    // 1. Live rollback: content succeeded (leaving tree matching c(0) manifest, e.g. additive skill)
    //    and ap failed -> MUST still invoke content-rollback.
    let mut m = Mock::new("live-uncond-rb");
    m.content_tree_after = Some(Some(c(0)));
    m.ap_exit = 1;
    m.ap_file_after = Some(Some(c(0)));
    let (v, exit) = m.run();
    assert_eq!(exit, 3, "{v}");
    assert_eq!(v["outcome"], "failed_restored", "{v}");
    assert_eq!(
        m.launched,
        [
            "ap-backup",
            "content-backup",
            "content",
            "ap",
            "content-rollback"
        ]
    );
    assert_eq!(m.read_marker().unwrap()["state"], "rolled_back");

    // 2. W2 recovery: staging marker, file at c(0), tree still passing c(0) manifest -> MUST still
    //    invoke content-rollback, and if content-rollback fails -> rollback_failed ("neither").
    let mut m = Mock::new("w2-uncond-rb-fail");
    let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
    let (cnt_bk, cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-10.tar");
    m.content_rb_exit = 1;
    let id_key = format!("act-ap.{}.1", c(1));
    let id = oid("install", &id_key);
    m.installs.push(json!({
        "id": id,
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": ap_sha},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": id_key,
            "state": "staging",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-21T00:00:00Z",
            "rollback_binary": ap_bk,
            "rollback_content": cnt_bk,
            "ap_backup_path": ap_bk,
            "ap_backup_sha256": ap_sha,
            "content_backup_path": cnt_bk,
            "content_backup_sha256": cnt_sha,
        })
        .to_string(),
    )
    .unwrap();
    let (v, exit) = m.run();
    assert_eq!(exit, 4, "{v}");
    assert_eq!(v["code"], "rollback_failed", "{v}");
    assert_eq!(m.launched, ["content-rollback"]);
    assert_eq!(m.read_marker().unwrap()["state"], "rollback_failed");
    assert_eq!(m.closes[0]["request_id"], format!("{id_key}.close"));
    assert_eq!(m.closes[0]["parameters"]["outcome"], "failed");
    assert_eq!(m.closes[0]["parameters"]["to"], "neither");
}

#[test]
fn w3_fsync_failure_leaves_staging_and_running_without_closing_failed() {
    let mut m = Mock::new("w3-fsync-fail");
    // Symlinking dst/.content-paths to /dev/null forces fsync() to fail with EINVAL even as root.
    m.on_ap_hook = Some(Box::new(|t| {
        let p = t.join("dst/.content-paths");
        let _ = fs::remove_file(&p);
        std::os::unix::fs::symlink("/dev/null", &p).unwrap();
    }));
    let (v, exit) = m.run();
    assert_eq!(exit, 2, "{v}");
    assert_eq!(v["code"], "fsync_failed", "{v}");
    assert!(
        m.closes.is_empty(),
        "must NOT close install as failed when fsync fails after pair_at(&tip)"
    );
    assert_eq!(m.read_marker().unwrap()["state"], "staging");
    assert_eq!(
        m.installs[0]["head"]["fields"]["status"]["value"],
        "running"
    );

    // Next startup W3a retries fsync -> writes committed -> closes installed.
    let _ = fs::remove_file(m.t.join("dst/.content-paths"));
    fs::write(m.t.join("dst/.content-paths"), "AGENTS.md\nskills/a\n").unwrap();
    m.on_ap_hook = None;
    m.launched.clear();
    let (v2, exit2) = m.run();
    assert_eq!(exit2, 0, "{v2}");
    assert_eq!(v2["end"], "current", "{v2}");
    assert!(m.launched.is_empty());
    assert_eq!(m.read_marker().unwrap()["state"], "committed");
    assert_eq!(m.closes[0]["parameters"]["outcome"], "installed");
    assert_eq!(m.closes[0]["parameters"]["to"], c(1));
    assert_eq!(
        m.closes[0]["request_id"],
        format!("act-ap.{}.1.close", c(1))
    );
}

#[test]
fn w3_terminal_marker_write_error_blocks_close_install() {
    let mut m = Mock::new("w3-marker-write-fail");
    // Replacing state/deploy-state.json with a directory forces atomic rename() to fail with EISDIR even as root.
    m.on_ap_hook = Some(Box::new(|t| {
        let mp = t.join("state/deploy-state.json");
        let saved = t.join("staging-saved.json");
        fs::rename(&mp, &saved).unwrap();
        fs::create_dir(&mp).unwrap();
    }));
    let (v, exit) = m.run();
    // Restore the saved staging marker before asserting and running W3a recovery.
    fs::remove_dir(m.marker_path()).unwrap();
    fs::rename(m.t.join("staging-saved.json"), m.marker_path()).unwrap();

    assert_eq!(exit, 2, "{v}");
    assert_eq!(v["code"], "deploy_state_write_failed", "{v}");
    assert!(
        m.closes.is_empty(),
        "must NEVER call close_install when terminal marker write fails"
    );
    assert_eq!(m.read_marker().unwrap()["state"], "staging");
    assert_eq!(
        m.installs[0]["head"]["fields"]["status"]["value"],
        "running"
    );

    // Next startup W3a commits cleanly and closes installed.
    m.on_ap_hook = None;
    let (v2, exit2) = m.run();
    assert_eq!(exit2, 0, "{v2}");
    assert_eq!(m.read_marker().unwrap()["state"], "committed");
    assert_eq!(m.closes[0]["parameters"]["outcome"], "installed");
    assert_eq!(
        m.closes[0]["request_id"],
        format!("act-ap.{}.1.close", c(1))
    );
}

#[test]
fn w5_stale_marker_when_host_moved_to_third_commit_closes_and_removes() {
    let mut m = Mock::new("w5-third-commit");
    let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
    let (cnt_bk, cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-11.tar");
    // Host moved to c(2) by a marker-unaware old ap while stale c(0)->c(1) marker & running install remained.
    m.file = Some(c(2));
    m.tree = Some(c(2));
    m.bytes = binary_bytes(&c(2));
    m.write_live_pair(&c(2));
    let id_key = format!("act-ap.{}.1", c(1));
    let id = oid("install", &id_key);
    m.installs.push(json!({
        "id": id,
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": ap_sha},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": id_key,
            "state": "committed",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-21T00:00:00Z",
            "rollback_binary": ap_bk,
            "rollback_content": cnt_bk,
            "ap_backup_path": ap_bk,
            "ap_backup_sha256": ap_sha,
            "content_backup_path": cnt_bk,
            "content_backup_sha256": cnt_sha,
        })
        .to_string(),
    )
    .unwrap();
    // Stop after reconciliation (no review for c(1) from c(2)).
    m.reviews.clear();
    let (v, exit) = m.run();
    assert_eq!(exit, 2, "{v}");
    assert_eq!(v["code"], "not_accepted", "{v}");
    assert!(
        m.read_marker().is_none(),
        "stale A->B marker must be removed when host is at C"
    );
    assert_eq!(m.closes[0]["request_id"], format!("{id_key}.close"));
    assert_eq!(m.closes[0]["parameters"]["outcome"], "installed");
    assert_eq!(m.closes[0]["parameters"]["to"], c(1));
    assert_eq!(v["closed"], json!({"install": id, "outcome": "installed"}));
}

#[test]
fn r2_1_staging_marker_write_failure_leaves_store_running_and_no_swap() {
    let mut m = Mock::new("r2-staging-write-fail");
    // Replace state/deploy-state.json with a directory after content-backup so writing staging
    // fails with EISDIR and cleanup cannot verify/remove the marker path.
    m.on_content_backup_hook = Some(Box::new(|t| {
        fs::create_dir(t.join("state/deploy-state.json")).unwrap();
    }));
    let (v, exit) = m.run();
    let _ = fs::remove_dir(m.marker_path());
    assert_eq!(exit, 2, "{v}");
    assert_eq!(v["code"], "deploy_state_unreadable", "{v}");
    assert_eq!(m.launched, ["ap-backup", "content-backup"]);
    assert!(
        m.closes.is_empty(),
        "must leave store running when staging marker write/cleanup fails"
    );
    assert_eq!(
        m.installs[0]["head"]["fields"]["status"]["value"],
        "running"
    );
}

#[test]
fn r2_2_pg_ddl_activate_failure_commits_and_resumes_and_w3a_requires_running() {
    // 1. A failed pg_ddl_step(Activate) after pair_at(&tip) still writes committed, runs the
    //    unit step, closes the attempt installed with pg_ddl_failed, and returns the error so the
    //    next call repairs DDL on the current path once the cause is cleared.
    let mut m = Mock::new("r2-pg-ddl-fail");
    m.timer_mode = true;
    m.on_ap_hook = Some(Box::new(|t| {
        fs::write(t.join("ont-state/ont/v2/backend.json"), "{corrupt").unwrap();
    }));
    let (v, exit) = m.run();
    assert_eq!(exit, 2, "{v}");
    assert_eq!(v["end"], "refused", "{v}");
    assert_eq!(v["outcome"], "installed", "{v}");
    assert_eq!(v["code"], "pg_ddl_failed", "{v}");
    assert!(
        v["units"].is_array(),
        "unit step must run before close: {v}"
    );
    assert_eq!(m.read_marker().unwrap()["state"], "committed");
    assert_eq!(m.closes.len(), 1);
    assert_eq!(m.closes[0]["parameters"]["outcome"], "installed");
    assert_eq!(m.closes[0]["parameters"]["to"], c(1));
    assert_eq!(m.closes[0]["parameters"]["code"], "pg_ddl_failed");

    // Once the store step cause is cleared, the next call repairs on the current path.
    fs::remove_file(m.t.join("ont-state/ont/v2/backend.json")).unwrap();
    m.launched.clear();
    m.on_ap_hook = None;
    let (v2, exit2) = m.run();
    assert_eq!(exit2, 0, "{v2}");
    assert!(
        matches!(v2["end"].as_str(), Some("current" | "ddl_activated")),
        "{v2}"
    );
    assert_eq!(m.read_marker().unwrap()["state"], "committed");
    assert!(m.launched.is_empty());

    // 2. While the store step still fails, a new tip T2 can still be delivered.
    let mut m = Mock::new("r2-pg-ddl-new-tip");
    m.timer_mode = true;
    m.on_ap_hook = Some(Box::new(|t| {
        fs::write(t.join("ont-state/ont/v2/backend.json"), "{corrupt").unwrap();
    }));
    let (v1, exit1) = m.run();
    assert_eq!(exit1, 2, "{v1}");
    assert_eq!(v1["code"], "pg_ddl_failed", "{v1}");
    assert_eq!(m.read_marker().unwrap()["state"], "committed");

    // Leave backend.json corrupt so the store step still fails, and advance origin/main to T2.
    m.launched.clear();
    m.on_ap_hook = None;
    m.tip_num = 2;
    m.content_tree_after = Some(Some(c(2)));
    m.ap_file_after = Some(Some(c(2)));
    let report_path = m.p("report.md");
    let report_sha = sha(&fs::read(&report_path).unwrap());
    m.reviews.push(json!({
        "id": oid("unit_review", "rv-2"),
        "head": {"fields": {
            "kind": {"value": "packet"},
            "repository": {"value": "o/r"},
            "head": {"value": h(2)},
            "verdict": {"value": "accept"},
            "status": {"value": "closed"},
            "report": {"value": report_path},
            "report_sha256": {"value": report_sha},
        }}
    }));
    let (v2, exit2) = m.run();
    assert_eq!(exit2, 2, "{v2}");
    assert_eq!(v2["code"], "pg_ddl_failed", "{v2}");
    assert!(
        m.launched.contains(&"content".to_owned()) && m.launched.contains(&"ap".to_owned()),
        "installers for T2 must run even while the store step still fails: {:?}",
        m.launched
    );
    assert_eq!(m.read_marker().unwrap()["state"], "committed");
    assert_eq!(m.read_marker().unwrap()["target_commit"], c(2));
    assert_eq!(m.closes.len(), 2);
    assert_eq!(m.closes[1]["parameters"]["outcome"], "installed");
    assert_eq!(m.closes[1]["parameters"]["to"], c(2));
    assert_eq!(m.closes[1]["parameters"]["code"], "pg_ddl_failed");

    // 3. W3a recovery with a staging marker at target when the store install is not running
    //    must refuse without flipping staging to committed.
    let mut m = Mock::new("r2-w3a-not-running");
    let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
    let (cnt_bk, cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-20.tar");
    m.file = Some(c(1));
    m.tree = Some(c(1));
    m.bytes = binary_bytes(&c(1));
    m.write_live_pair(&c(1));
    let id_key = format!("act-ap.{}.1", c(1));
    m.installs.push(json!({
        "id": oid("install", &id_key),
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": ap_sha},
            "status": {"value": "closed"},
            "outcome": {"value": "failed"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": id_key,
            "state": "staging",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-21T00:00:00Z",
            "rollback_binary": ap_bk,
            "rollback_content": cnt_bk,
            "ap_backup_path": ap_bk,
            "ap_backup_sha256": ap_sha,
            "content_backup_path": cnt_bk,
            "content_backup_sha256": cnt_sha,
        })
        .to_string(),
    )
    .unwrap();
    let (v, exit) = m.run();
    assert_eq!(exit, 2, "{v}");
    assert_eq!(v["code"], "deploy_state_unreadable", "{v}");
    assert_eq!(v["detail"]["why"], "install_not_running", "{v}");
    assert_eq!(m.read_marker().unwrap()["state"], "staging");
    assert!(m.closes.is_empty());
}

#[test]
fn r2_2_pg_ddl_activate_failure_preserves_units_failed_across_second_run() {
    // 1. Both pg_ddl_step(Activate) and a new timer's `enable --now` fail in run 1 of a timer
    //    invocation; run 2 of the same invocation repairs DDL cleanly. `units_failed` must take
    //    precedence over `pg_ddl_failed` in `close_install`, and `last.json` must keep run 1's
    //    record (R84).
    let mut m = Mock::new("r2-pg-ddl-and-timer-fail");
    m.timer_mode = true;
    m.invocation = Some("inv-pg-units-1".into());
    m.deploy_units = vec![("new.timer".into(), "[Timer]\nOnCalendar=hourly\n".into())];
    m.systemctl_fails = vec!["enable --now new.timer".into()];
    m.systemctl_disabled = vec!["new.timer".into()];
    m.on_ap_hook = Some(Box::new(|t| {
        fs::write(t.join("ont-state/ont/v2/backend.json"), "{corrupt").unwrap();
    }));
    let (v1, exit1) = m.run();
    assert_eq!(exit1, 2, "{v1}");
    assert_eq!(v1["end"], "refused", "{v1}");
    assert_eq!(v1["outcome"], "installed", "{v1}");
    assert_eq!(v1["code"], "pg_ddl_failed", "{v1}");
    assert_eq!(v1["detail"]["units_code"], "units_failed", "{v1}");
    assert_eq!(m.closes.len(), 1);
    assert_eq!(m.closes[0]["parameters"]["outcome"], "installed");
    assert_eq!(
        m.closes[0]["parameters"]["code"], "units_failed",
        "units_failed must take precedence over pg_ddl_failed in close_install (R30, R51)"
    );
    assert_eq!(m.read_last().unwrap(), v1);

    // Clear the store error and run the second ExecStart of the same systemd invocation.
    fs::remove_file(m.t.join("ont-state/ont/v2/backend.json")).unwrap();
    m.on_ap_hook = None;
    let (v2, exit2) = m.run();
    assert_eq!(exit2, 0, "{v2}");
    assert!(
        matches!(v2["end"].as_str(), Some("current" | "ddl_activated")),
        "{v2}"
    );
    assert_eq!(
        m.read_last().unwrap(),
        v1,
        "last.json must keep run 1 when its units step failed even after run 2 clears pg_ddl"
    );

    // 2. Unit failure without a per-row `failed` marker (`daemon-reload` fails while rows say
    //    `written` / `enabled: null`) must still take precedence in close_install and keep run 1.
    let mut m = Mock::new("r2-pg-ddl-and-reload-fail");
    m.timer_mode = true;
    m.invocation = Some("inv-pg-units-2".into());
    m.deploy_units = vec![("s.service".into(), "[Unit]\nDescription=s\n".into())];
    m.systemctl_fails = vec!["daemon-reload".into()];
    m.on_ap_hook = Some(Box::new(|t| {
        fs::write(t.join("ont-state/ont/v2/backend.json"), "{corrupt").unwrap();
    }));
    let (v1, exit1) = m.run();
    assert_eq!(exit1, 2, "{v1}");
    assert_eq!(v1["code"], "pg_ddl_failed", "{v1}");
    assert_eq!(v1["detail"]["units_code"], "units_failed", "{v1}");
    assert_eq!(m.closes[0]["parameters"]["code"], "units_failed");

    fs::remove_file(m.t.join("ont-state/ont/v2/backend.json")).unwrap();
    m.on_ap_hook = None;
    let (v2, exit2) = m.run();
    assert_eq!(exit2, 0, "{v2}");
    assert!(matches!(
        v2["end"].as_str(),
        Some("current" | "ddl_activated")
    ));
    assert_eq!(
        m.read_last().unwrap(),
        v1,
        "last.json must keep run 1 after daemon-reload failure"
    );

    // 3. Control: when units succeed and only pg_ddl_step(Activate) fails, run 2's clean recovery
    //    replaces last.json.
    let mut m = Mock::new("r2-pg-ddl-only-units-ok");
    m.timer_mode = true;
    m.invocation = Some("inv-pg-units-3".into());
    m.deploy_units = vec![("ok.timer".into(), "[Timer]\nOnCalendar=hourly\n".into())];
    m.on_ap_hook = Some(Box::new(|t| {
        fs::write(t.join("ont-state/ont/v2/backend.json"), "{corrupt").unwrap();
    }));
    let (v1, exit1) = m.run();
    assert_eq!(exit1, 2, "{v1}");
    assert_eq!(v1["code"], "pg_ddl_failed", "{v1}");
    assert!(v1["detail"].get("units_code").is_none(), "{v1}");
    assert_eq!(m.closes[0]["parameters"]["code"], "pg_ddl_failed");

    fs::remove_file(m.t.join("ont-state/ont/v2/backend.json")).unwrap();
    m.on_ap_hook = None;
    let (v2, exit2) = m.run();
    assert_eq!(exit2, 0, "{v2}");
    assert_eq!(
        m.read_last().unwrap(),
        v2,
        "clean run 2 must replace last.json when run 1 had no unit failure"
    );

    // 4. Existing operator-disabled timer whose file changes at T: `units()` records
    //    `enabled: false` without failing the unit step (R50, R51). When run 1 hits a store
    //    failure and run 2 of the same invocation repairs DDL cleanly, `last.json` must hold run 2.
    let mut m = Mock::new("r2-pg-ddl-existing-disabled-timer");
    m.timer_mode = true;
    m.invocation = Some("inv-pg-units-4".into());
    let old_timer = "[Timer]\nOnCalendar=daily\n";
    let new_timer = "[Timer]\nOnCalendar=hourly\n";
    m.base_deploy_units = vec![("existing.timer".into(), old_timer.into())];
    m.deploy_units = vec![("existing.timer".into(), new_timer.into())];
    fs::write(m.t.join("units/existing.timer"), old_timer).unwrap();
    m.systemctl_disabled = vec!["existing.timer".into()];
    m.on_ap_hook = Some(Box::new(|t| {
        fs::write(t.join("ont-state/ont/v2/backend.json"), "{corrupt").unwrap();
    }));
    let (v1, exit1) = m.run();
    assert_eq!(exit1, 2, "{v1}");
    assert_eq!(v1["end"], "refused", "{v1}");
    assert_eq!(v1["outcome"], "installed", "{v1}");
    assert_eq!(v1["code"], "pg_ddl_failed", "{v1}");
    assert!(v1["detail"].get("units_code").is_none(), "{v1}");
    assert_eq!(v1["units"][0]["result"], "written", "{v1}");
    assert_eq!(v1["units"][0]["enabled"], false, "{v1}");
    assert_eq!(m.closes[0]["parameters"]["code"], "pg_ddl_failed");
    assert_eq!(m.read_last().unwrap(), v1);

    fs::remove_file(m.t.join("ont-state/ont/v2/backend.json")).unwrap();
    m.on_ap_hook = None;
    let (v2, exit2) = m.run();
    assert_eq!(exit2, 0, "{v2}");
    assert!(
        matches!(v2["end"].as_str(), Some("current" | "ddl_activated")),
        "{v2}"
    );
    assert_eq!(
        m.read_last().unwrap(),
        v2,
        "an existing operator-disabled timer must not pin run 1 over clean run 2"
    );

    // 5. Same existing operator-disabled timer changed in a clean run 1 (`installed`, `code: null`)
    //    followed by a failing run 2 on a newer tip T2 (`refused:not_accepted`, exit 2): run 2's
    //    refusal must overwrite `last.json` rather than staying hidden behind run 1.
    let mut m = Mock::new("r2-existing-disabled-timer-then-run2-refused");
    m.timer_mode = true;
    m.invocation = Some("inv-pg-units-5".into());
    m.base_deploy_units = vec![("existing.timer".into(), old_timer.into())];
    m.deploy_units = vec![("existing.timer".into(), new_timer.into())];
    fs::write(m.t.join("units/existing.timer"), old_timer).unwrap();
    m.systemctl_disabled = vec!["existing.timer".into()];
    let (v1, exit1) = m.run();
    assert_eq!(exit1, 0, "{v1}");
    assert_eq!(v1["end"], "installed", "{v1}");
    assert!(v1["code"].is_null(), "{v1}");
    assert_eq!(v1["units"][0]["result"], "written", "{v1}");
    assert_eq!(v1["units"][0]["enabled"], false, "{v1}");
    assert_eq!(m.read_last().unwrap(), v1);

    m.tip_num = 2;
    let (v2, exit2) = m.run();
    assert_eq!(exit2, 2, "{v2}");
    assert_eq!(v2["end"], "refused", "{v2}");
    assert_eq!(v2["code"], "not_accepted", "{v2}");
    assert_eq!(
        m.read_last().unwrap(),
        v2,
        "run 2 refusal must overwrite run 1 when run 1 only changed an operator-disabled timer"
    );
}

#[test]
fn r2_3_w1_with_prior_terminal_marker_cleans_orphans_preserves_handles_and_uses_native_key() {
    let mut m = Mock::new("r2-w1-prior-marker");
    // Host is currently at B = c(1); deploy-state.json holds committed A->B (c(0)->c(1)).
    m.file = Some(c(1));
    m.tree = Some(c(1));
    m.bytes = binary_bytes(&c(1));
    m.write_live_pair(&c(1));
    let (ab_ap_bk, ab_ap_sha) = m.write_ap_backup(&c(0));
    let (ab_cnt_bk, ab_cnt_sha) =
        m.write_content_backup(&c(0), "agents-before-20261221T000000Z-1.tar");
    // Orphan tarball created in B->C's pre-staging crash.
    let (bc_orphan_tar, _) = m.write_content_backup(&c(1), "agents-before-20261221T000005Z-2.tar");

    let ab_key = format!("act-ap.{}.1", c(1));
    let bc_key = format!("act-ap.{}.1", c(2));
    let bc_id = oid("install", &bc_key);
    m.installs.push(json!({
        "id": oid("install", &ab_key),
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": ab_ap_sha},
            "status": {"value": "closed"},
            "outcome": {"value": "installed"},
            "rollback_binary": {"value": ab_ap_bk},
            "rollback_content": {"value": ab_cnt_bk},
            "started_at": {"value": "2026-12-20T23:59:59Z"},
        }}
    }));
    // Running B->C install with started_at in the EXACT SAME second as A->B's tarball.
    m.installs.push(json!({
        "id": bc_id,
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(2)},
            "attempt": {"value": 1},
            "from": {"value": c(1)},
            "from_sha256": {"value": sha(&binary_bytes(&c(1)))},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": ab_key,
            "state": "committed",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-20T23:59:59Z",
            "rollback_binary": ab_ap_bk,
            "rollback_content": ab_cnt_bk,
            "ap_backup_path": ab_ap_bk,
            "ap_backup_sha256": ab_ap_sha,
            "content_backup_path": ab_cnt_bk,
            "content_backup_sha256": ab_cnt_sha,
        })
        .to_string(),
    )
    .unwrap();

    let (v, exit) = m.run();
    assert_eq!(exit, 0, "{v}");
    assert!(
        Path::new(&ab_cnt_bk).exists(),
        "A->B referenced tarball created in same second MUST be preserved"
    );
    assert!(
        !Path::new(&bc_orphan_tar).exists(),
        "B->C orphan tarball MUST be removed"
    );
    assert_eq!(m.closes[0]["request_id"], format!("{bc_key}.close"));
    assert_eq!(m.closes[0]["parameters"]["outcome"], "not_started");
    assert_eq!(m.closes[0]["parameters"]["to"], c(1));
    assert_eq!(m.closes[0]["parameters"]["code"], "dead_call");
    assert_eq!(
        v["closed"],
        json!({"install": bc_id, "outcome": "not_started"})
    );
}

#[test]
fn r2_4_safe_orphan_deletion_protects_store_refs_and_propagates_errors() {
    // 1. No deploy-state.json: closed store install references tarball created in SAME second
    //    as running install's started_at -> referenced tarball preserved, unreferenced deleted.
    let mut m = Mock::new("r2-orphan-store-ref");
    let (ref_tar, _) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-1.tar");
    let (orphan_tar, _) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-2.tar");
    m.installs.push(json!({
        "id": oid("install", "act-prev"),
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(0)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "status": {"value": "closed"},
            "outcome": {"value": "installed"},
            "rollback_content": {"value": ref_tar},
            "started_at": {"value": "2026-12-20T23:59:59Z"},
        }}
    }));
    let run_key = format!("act-ap.{}.1", c(1));
    m.installs.push(json!({
        "id": oid("install", &run_key),
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": sha(&binary_bytes(&c(0)))},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    let (v, exit) = m.run();
    assert_eq!(exit, 0, "{v}");
    assert!(
        Path::new(&ref_tar).exists(),
        "store-referenced tarball must never be deleted even in same second as started_at"
    );
    assert!(
        !Path::new(&orphan_tar).exists(),
        "unreferenced orphan tarball in same second must be deleted"
    );

    // 2. Undeletable orphan tarball (directory -> EISDIR even as root) propagates orphan_cleanup_failed.
    let mut m = Mock::new("r2-orphan-del-err");
    let bad_orphan =
        m.t.join("content-backup/agents-before-20261221T000005Z-99.tar");
    fs::create_dir(&bad_orphan).unwrap();
    let run_key = format!("act-ap.{}.1", c(1));
    m.installs.push(json!({
        "id": oid("install", &run_key),
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": sha(&binary_bytes(&c(0)))},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    let (v, exit) = m.run();
    assert_eq!(exit, 2, "{v}");
    assert_eq!(v["code"], "orphan_cleanup_failed", "{v}");
    assert!(
        v["detail"]["errors"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "deletion error must be recorded: {v}"
    );
    assert!(
        m.closes.is_empty(),
        "must not close attempt when orphan cleanup failed"
    );
}

#[test]
fn r2_5_strict_rollback_handle_adoption_requires_rollback_check() {
    // 1. W3a: tarball + .sha256 + .paths exist, rollback-check fails -> rollback_content MUST be null/omitted.
    let mut m = Mock::new("r2-w3a-no-adopt");
    let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
    let (cnt_bk, cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-30.tar");
    m.refuse_rollback_check_for = Some(cnt_bk.clone());
    m.file = Some(c(1));
    m.tree = Some(c(1));
    m.bytes = binary_bytes(&c(1));
    m.write_live_pair(&c(1));
    let id_key = format!("act-ap.{}.1", c(1));
    m.installs.push(json!({
        "id": oid("install", &id_key),
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": ap_sha},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": id_key,
            "state": "staging",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-21T00:00:00Z",
            "rollback_binary": ap_bk,
            "rollback_content": cnt_bk,
            "ap_backup_path": ap_bk,
            "ap_backup_sha256": ap_sha,
            "content_backup_path": cnt_bk,
            "content_backup_sha256": cnt_sha,
        })
        .to_string(),
    )
    .unwrap();
    let (v, exit) = m.run();
    assert_eq!(exit, 0, "{v}");
    assert!(m.read_marker().unwrap()["rollback_content"].is_null());
    assert!(
        m.closes[0]["parameters"].get("rollback_content").is_none(),
        "must not record rollback_content when rollback-check fails: {:?}",
        m.closes[0]
    );

    // 2. W2 -> W4: tarball + .sha256 + .paths exist, rollback-check fails -> rollback_failed with null rollback_content.
    let mut m = Mock::new("r2-w2-no-adopt");
    let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
    let (cnt_bk, cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-31.tar");
    m.refuse_rollback_check_for = Some(cnt_bk.clone());
    m.tree = None;
    let id_key = format!("act-ap.{}.1", c(1));
    m.installs.push(json!({
        "id": oid("install", &id_key),
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": ap_sha},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": id_key,
            "state": "staging",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-21T00:00:00Z",
            "rollback_binary": ap_bk,
            "rollback_content": cnt_bk,
            "ap_backup_path": ap_bk,
            "ap_backup_sha256": ap_sha,
            "content_backup_path": cnt_bk,
            "content_backup_sha256": cnt_sha,
        })
        .to_string(),
    )
    .unwrap();
    let (v, exit) = m.run();
    assert_eq!(exit, 4, "{v}");
    assert_eq!(v["code"], "rollback_failed", "{v}");
    assert!(m.read_marker().unwrap()["rollback_content"].is_null());
    assert_eq!(m.closes[0]["parameters"]["to"], "neither");
    assert!(
        m.closes[0]["parameters"].get("rollback_content").is_none(),
        "must not adopt unverified rollback_content in W2->W4: {:?}",
        m.closes[0]
    );

    // 3. W3b: committed marker with rollback_content: null must NOT adopt content_backup_path.
    let mut m = Mock::new("r2-w3b-no-fallback");
    let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
    let (cnt_bk, cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-32.tar");
    m.file = Some(c(1));
    m.tree = Some(c(1));
    m.write_live_pair(&c(1));
    let id_key = format!("act-ap.{}.1", c(1));
    m.installs.push(json!({
        "id": oid("install", &id_key),
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": ap_sha},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": id_key,
            "state": "committed",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-21T00:00:00Z",
            "rollback_binary": ap_bk,
            "rollback_content": null,
            "ap_backup_path": ap_bk,
            "ap_backup_sha256": ap_sha,
            "content_backup_path": cnt_bk,
            "content_backup_sha256": cnt_sha,
        })
        .to_string(),
    )
    .unwrap();
    let (v, exit) = m.run();
    assert_eq!(exit, 0, "{v}");
    assert!(
        m.closes[0]["parameters"].get("rollback_content").is_none(),
        "W3b must not fall back from null rollback_content to content_backup_path: {:?}",
        m.closes[0]
    );
}

#[test]
fn w3_hardening_w3b_rollback_check_and_rollback_failed_to_target() {
    // 1. W3b committed marker whose rollback_content fails rollback-check must omit it from close_install.
    let mut m = Mock::new("w3b-rbcheck-fail");
    let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
    let (cnt_bk, cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-41.tar");
    m.refuse_rollback_check_for = Some(cnt_bk.clone());
    m.file = Some(c(1));
    m.tree = Some(c(1));
    m.write_live_pair(&c(1));
    let id_key = format!("act-ap.{}.1", c(1));
    m.installs.push(json!({
        "id": oid("install", &id_key),
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": ap_sha},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": id_key,
            "state": "committed",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-21T00:00:00Z",
            "rollback_binary": ap_bk,
            "rollback_content": cnt_bk,
            "ap_backup_path": ap_bk,
            "ap_backup_sha256": ap_sha,
            "content_backup_path": cnt_bk,
            "content_backup_sha256": cnt_sha,
        })
        .to_string(),
    )
    .unwrap();
    let (v, exit) = m.run();
    assert_eq!(exit, 0, "{v}");
    assert!(
        m.closes[0]["parameters"].get("rollback_content").is_none(),
        "W3b must verify rollback_content via rollback-check before passing to close_install: {:?}",
        m.closes[0]
    );

    // 2. W3b rollback_failed when pair_at(&target_commit) holds (e.g. PG DDL failure) passes to = target_commit.
    let mut m = Mock::new("w3b-rbfail-at-tip");
    let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
    let (cnt_bk, cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-42.tar");
    m.file = Some(c(1));
    m.tree = Some(c(1));
    m.write_live_pair(&c(1));
    let id_key = format!("act-ap.{}.1", c(1));
    m.installs.push(json!({
        "id": oid("install", &id_key),
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": ap_sha},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": id_key,
            "state": "rollback_failed",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-21T00:00:00Z",
            "rollback_binary": ap_bk,
            "rollback_content": cnt_bk,
            "ap_backup_path": ap_bk,
            "ap_backup_sha256": ap_sha,
            "content_backup_path": cnt_bk,
            "content_backup_sha256": cnt_sha,
        })
        .to_string(),
    )
    .unwrap();
    let (v, exit) = m.run();
    assert_eq!(exit, 4, "{v}");
    assert_eq!(v["code"], "rollback_failed", "{v}");
    let close = &m.closes[0]["parameters"];
    assert_eq!(close["outcome"], "failed", "{close}");
    assert_eq!(
        close["to"],
        c(1),
        "rollback_failed at target_commit must close with to = target_commit: {close}"
    );

    // 3. Orphan deletion keeps tarball referenced through a symlink path (canonicalized equality).
    let mut m = Mock::new("w3-orphan-canon");
    let (cnt_bk, _cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-43.tar");
    // Make bundle look incomplete so orphan cleanup would delete it if not retained via keep set.
    let _ = fs::remove_file(format!("{cnt_bk}.paths"));
    let link_dir = m.t.join("bk-symlink");
    std::os::unix::fs::symlink(m.t.join("content-backup"), &link_dir).unwrap();
    let link_path = link_dir.join("agents-before-20261221T000000Z-43.tar");
    m.installs.push(json!({
        "id": oid("install", &format!("act-ap.{}.1", c(0))),
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(0)},
            "attempt": {"value": 1},
            "status": {"value": "closed"},
            "outcome": {"value": "installed"},
            "to": {"value": c(0)},
            "rollback_content": {"value": link_path.to_string_lossy()},
        }}
    }));
    let (v, exit) = m.run();
    assert_eq!(exit, 0, "{v}");
    assert!(
        Path::new(&cnt_bk).exists(),
        "orphan cleanup must keep tarball referenced via canonicalized symlink path"
    );
}

#[test]
fn w3_close_install_timings_and_omit_unreached_phases() {
    // 1. Successful forward install emits integer duration_seconds, deliver_wait_seconds, build_seconds.
    let mut m = Mock::new("w3-timings-full");
    let (v, exit) = m.run();
    assert_eq!(exit, 0, "{v}");
    assert_eq!(m.closes.len(), 1);
    let close = &m.closes[0]["parameters"];
    for k in ["duration_seconds", "deliver_wait_seconds", "build_seconds"] {
        assert!(
            close.get(k).and_then(Value::as_i64).is_some_and(|n| n >= 0),
            "expected non-negative integer {k} on full install close_install: {close}"
        );
    }

    // 2. Early abort before step 9c (rollback-check failure) omits build_seconds (unreached phase).
    let mut m = Mock::new("w3-timings-early-abort");
    m.refuse_rollback_check = true;
    let (v, exit) = m.run();
    assert_eq!(exit, 3, "{v}");
    assert_eq!(m.closes.len(), 1);
    let close = &m.closes[0]["parameters"];
    assert!(
        close.get("build_seconds").is_none(),
        "early abort before build must omit build_seconds: {close}"
    );
    assert!(
        close
            .get("deliver_wait_seconds")
            .and_then(Value::as_i64)
            .is_some(),
        "deliver_wait_seconds should be present after room(): {close}"
    );
    assert!(
        close
            .get("duration_seconds")
            .and_then(Value::as_i64)
            .is_some(),
        "duration_seconds should be present after start(): {close}"
    );

    // 3. W3b dead recovery omits deliver_wait_seconds and build_seconds (neither reached).
    let mut m = Mock::new("w3-timings-w3b");
    let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
    let (cnt_bk, cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-44.tar");
    m.file = Some(c(1));
    m.tree = Some(c(1));
    m.write_live_pair(&c(1));
    let id_key = format!("act-ap.{}.1", c(1));
    m.installs.push(json!({
        "id": oid("install", &id_key),
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": ap_sha},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": id_key,
            "state": "committed",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-21T00:00:00Z",
            "rollback_binary": ap_bk,
            "rollback_content": cnt_bk,
            "ap_backup_path": ap_bk,
            "ap_backup_sha256": ap_sha,
            "content_backup_path": cnt_bk,
            "content_backup_sha256": cnt_sha,
        })
        .to_string(),
    )
    .unwrap();
    let (v, exit) = m.run();
    assert_eq!(exit, 0, "{v}");
    let close = &m.closes[0]["parameters"];
    assert!(
        close.get("deliver_wait_seconds").is_none(),
        "W3b recovery must omit unreached deliver_wait_seconds: {close}"
    );
    assert!(
        close.get("build_seconds").is_none(),
        "W3b recovery must omit unreached build_seconds: {close}"
    );

    // 4. W3b recovery forwards deliver_wait_seconds and build_seconds persisted in deploy-state.json.
    let mut m = Mock::new("w3-timings-w3b-persisted");
    let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
    let (cnt_bk, cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-45.tar");
    m.file = Some(c(1));
    m.tree = Some(c(1));
    m.write_live_pair(&c(1));
    let id_key = format!("act-ap.{}.1", c(1));
    m.installs.push(json!({
        "id": oid("install", &id_key),
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": ap_sha},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": id_key,
            "state": "committed",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-21T00:00:00Z",
            "deliver_wait_seconds": 12,
            "build_seconds": 45,
            "rollback_binary": ap_bk,
            "rollback_content": cnt_bk,
            "ap_backup_path": ap_bk,
            "ap_backup_sha256": ap_sha,
            "content_backup_path": cnt_bk,
            "content_backup_sha256": cnt_sha,
        })
        .to_string(),
    )
    .unwrap();
    let (v, exit) = m.run();
    assert_eq!(exit, 0, "{v}");
    let close = &m.closes[0]["parameters"];
    assert_eq!(
        close.get("deliver_wait_seconds").and_then(Value::as_i64),
        Some(12),
        "W3b recovery must forward persisted deliver_wait_seconds: {close}"
    );
    assert_eq!(
        close.get("build_seconds").and_then(Value::as_i64),
        Some(45),
        "W3b recovery must forward persisted build_seconds: {close}"
    );
}

#[test]
fn w3a_recovery_runs_units_and_retires_removed_unit() {
    let mut m = Mock::new("w3a-units");
    let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
    let (cnt_bk, cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-91.tar");
    let old_timer = "[Timer]\nOnCalendar=daily\n";
    let app_v1 = "[Unit]\nDescription=v1\n";
    let app_v2 = "[Unit]\nDescription=v2\n";
    m.base_deploy_units = vec![
        ("old-job.timer".into(), old_timer.into()),
        ("app.service".into(), app_v1.into()),
    ];
    m.deploy_units = vec![("app.service".into(), app_v2.into())];
    fs::write(m.t.join("units/old-job.timer"), old_timer).unwrap();
    fs::write(m.t.join("units/app.service"), app_v1).unwrap();
    m.file = Some(c(1));
    m.tree = Some(c(1));
    m.bytes = binary_bytes(&c(1));
    m.write_live_pair(&c(1));
    let id_key = format!("act-ap.{}.1", c(1));
    m.installs.push(json!({
        "id": oid("install", &id_key),
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": ap_sha},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": id_key,
            "state": "staging",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-21T00:00:00Z",
            "rollback_binary": ap_bk,
            "rollback_content": cnt_bk,
            "ap_backup_path": ap_bk,
            "ap_backup_sha256": ap_sha,
            "content_backup_path": cnt_bk,
            "content_backup_sha256": cnt_sha,
        })
        .to_string(),
    )
    .unwrap();

    let (v, exit) = m.run();
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["end"], "current", "{v}");
    assert_eq!(m.read_marker().unwrap()["state"], "committed");
    assert_eq!(m.closes[0]["parameters"]["outcome"], "installed");
    assert!(v["units"].is_array(), "W3a recovery must run units(): {v}");
    assert!(
        !m.t.join("units/old-job.timer").exists(),
        "W3a recovery must remove old-job.timer; units={:?} systemctl={:?}",
        v["units"],
        m.systemctl_calls
    );
    assert_eq!(
        fs::read_to_string(m.t.join("units/app.service")).unwrap(),
        app_v2,
        "W3a recovery must update app.service to v2"
    );
    assert!(
        m.systemctl_calls
            .iter()
            .any(|a| a == &["disable", "--now", "old-job.timer"]),
        "W3a recovery must disable --now old-job.timer: {:?}",
        m.systemctl_calls
    );
}

#[test]
fn w3b_recovery_runs_units_and_retires_removed_unit() {
    let mut m = Mock::new("w3b-units");
    let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
    let (cnt_bk, cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-92.tar");
    let old_timer = "[Timer]\nOnCalendar=daily\n";
    let app_v1 = "[Unit]\nDescription=v1\n";
    let app_v2 = "[Unit]\nDescription=v2\n";
    m.base_deploy_units = vec![
        ("old-job.timer".into(), old_timer.into()),
        ("app.service".into(), app_v1.into()),
    ];
    m.deploy_units = vec![("app.service".into(), app_v2.into())];
    fs::write(m.t.join("units/old-job.timer"), old_timer).unwrap();
    fs::write(m.t.join("units/app.service"), app_v1).unwrap();
    m.file = Some(c(1));
    m.tree = Some(c(1));
    m.bytes = binary_bytes(&c(1));
    m.write_live_pair(&c(1));
    let id_key = format!("act-ap.{}.1", c(1));
    m.installs.push(json!({
        "id": oid("install", &id_key),
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": ap_sha},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": id_key,
            "state": "committed",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-21T00:00:00Z",
            "rollback_binary": ap_bk,
            "rollback_content": cnt_bk,
            "ap_backup_path": ap_bk,
            "ap_backup_sha256": ap_sha,
            "content_backup_path": cnt_bk,
            "content_backup_sha256": cnt_sha,
        })
        .to_string(),
    )
    .unwrap();

    let (v, exit) = m.run();
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["end"], "current", "{v}");
    assert_eq!(m.closes[0]["parameters"]["outcome"], "installed");
    assert!(v["units"].is_array(), "W3b recovery must run units(): {v}");
    assert!(
        !m.t.join("units/old-job.timer").exists(),
        "W3b recovery must remove old-job.timer; units={:?} systemctl={:?}",
        v["units"],
        m.systemctl_calls
    );
    assert_eq!(
        fs::read_to_string(m.t.join("units/app.service")).unwrap(),
        app_v2,
        "W3b recovery must update app.service to v2"
    );
    assert!(
        m.systemctl_calls
            .iter()
            .any(|a| a == &["disable", "--now", "old-job.timer"]),
        "W3b recovery must disable --now old-job.timer: {:?}",
        m.systemctl_calls
    );
}

#[test]
fn w3a_recovery_propagates_units_failed_code() {
    let mut m = Mock::new("w3a-units-fail");
    let (ap_bk, ap_sha) = m.write_ap_backup(&c(0));
    let (cnt_bk, cnt_sha) = m.write_content_backup(&c(0), "agents-before-20261221T000000Z-93.tar");
    let old_timer = "[Timer]\nOnCalendar=daily\n";
    m.base_deploy_units = vec![("old-job.timer".into(), old_timer.into())];
    m.deploy_units = vec![];
    fs::write(m.t.join("units/old-job.timer"), old_timer).unwrap();
    m.systemctl_fails = vec!["disable --now old-job.timer".into()];
    m.file = Some(c(1));
    m.tree = Some(c(1));
    m.bytes = binary_bytes(&c(1));
    m.write_live_pair(&c(1));
    let id_key = format!("act-ap.{}.1", c(1));
    m.installs.push(json!({
        "id": oid("install", &id_key),
        "head": {"fields": {
            "target": {"value": target()},
            "host": {"value": oid("host", "local")},
            "kind": {"value": "forward"},
            "commit": {"value": c(1)},
            "attempt": {"value": 1},
            "from": {"value": c(0)},
            "from_sha256": {"value": ap_sha},
            "status": {"value": "running"},
            "started_at": {"value": "2026-12-21T00:00:00Z"},
        }}
    }));
    fs::write(
        m.marker_path(),
        json!({
            "schema": 1,
            "install_id": id_key,
            "state": "staging",
            "from_commit": c(0),
            "target_commit": c(1),
            "started_at": "2026-12-21T00:00:00Z",
            "rollback_binary": ap_bk,
            "rollback_content": cnt_bk,
            "ap_backup_path": ap_bk,
            "ap_backup_sha256": ap_sha,
            "content_backup_path": cnt_bk,
            "content_backup_sha256": cnt_sha,
        })
        .to_string(),
    )
    .unwrap();

    let (v, exit) = m.run();
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["end"], "current", "{v}");
    assert_eq!(v["code"], "units_failed", "{v}");
    assert_eq!(m.closes[0]["parameters"]["outcome"], "installed");
    assert_eq!(m.closes[0]["parameters"]["code"], "units_failed");
    assert!(m.t.join("units/old-job.timer").exists());
}
