//! The command/option admission table is also the JSON usage source.
use crate::{Failure, Refusal};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    SchemaCheck,
    SchemaInstall,
    SchemaPlan,
    SchemaGen,
    Describe,
    Get,
    Backup,
    BackupRetireStaleV2,
    Index,
    Search,
    Around,
    Aggregate,
    Log,
    Read,
    Render,
    ActionList,
    ActionOptions,
    ActionValidate,
    ActionApply,
    ActionBatch,
    Scenario,
    Fn,
    Mcp,
    Serve,
    PgCheckDdl,
    PgRefreshDdl,
    PgRollbackDdl,
    PgReconcileIndexes,
}
struct Spec {
    command: Command,
    words: &'static [&'static str],
    files: &'static [usize],
    form: &'static str,
    options: &'static [&'static str],
    stdin: bool,
    fields: &'static str,
    example: &'static str,
}
use Command::*;
const SPECS: &[Spec] = &[
    Spec {
        command: SchemaCheck,
        words: &["schema", "check"],
        files: &[1],
        form: "schema check FILE",
        options: &[],
        stdin: false,
        fields: "",
        example: "ont schema check /tmp/work.schema.json",
    },
    Spec {
        command: SchemaInstall,
        words: &["schema", "install"],
        files: &[0, 1],
        form: "schema install FILE | schema install --from CHECKOUT --commit SHA --path PATH",
        options: &[
            "--source-repository",
            "--source-commit",
            "--from",
            "--commit",
            "--path",
            "--sql-store",
            "--accepted-by",
        ],
        stdin: false,
        fields: "",
        example: "ont schema install --from /repo --commit <sha> --path work.schema.json",
    },
    Spec {
        command: SchemaPlan,
        words: &["schema", "plan"],
        files: &[1],
        form: "schema plan FILE [--markdown]",
        options: &["--sql-store", "--markdown"],
        stdin: false,
        fields: "",
        example: "ont --sql-store DIR schema plan work.schema.json",
    },
    Spec {
        command: SchemaGen,
        words: &["schema", "gen"],
        files: &[1],
        form: "schema gen FILE",
        options: &[],
        stdin: false,
        fields: "",
        example: "ont schema gen /tmp/work.schema.json",
    },
    Spec {
        command: Describe,
        words: &["describe"],
        files: &[0],
        form: "describe",
        options: &["--sql-store", "--door-assertion-fd"],
        stdin: true,
        fields: "op?: describe|null; domain?: string|null; object_type?: string|null",
        example: "echo '{}' | ont describe",
    },
    Spec {
        command: Get,
        words: &["get"],
        files: &[0],
        form: "get",
        options: &["--sql-store", "--door-assertion-fd"],
        stdin: true,
        fields: "op?: get|null; id: {object_type:string,namespace:{instance:string,account:string},native_key:string}",
        example: "echo '{\"id\":{\"object_type\":\"task\",\"namespace\":{\"instance\":\"local\",\"account\":\"root\"},\"native_key\":\"demo\"}}' | ont get",
    },
    Spec {
        command: Backup,
        words: &["backup"],
        files: &[0],
        form: "backup [--no-prune]",
        options: &["--sql-store"],
        stdin: false,
        fields: "",
        example: "ont backup",
    },
    Spec {
        command: BackupRetireStaleV2,
        words: &["backup", "retire-stale-v2"],
        files: &[0],
        form: "backup retire-stale-v2 --tier2-dir DIR",
        options: &[
            "--sql-store",
            "--v2-dir",
            "--academy-dir",
            "--shim",
            "--tier2-dir",
        ],
        stdin: false,
        fields: "",
        example: "ont backup retire-stale-v2 --tier2-dir DIR",
    },
    Spec {
        command: Index,
        words: &["index"],
        files: &[0],
        form: "index [--source NAME]...",
        options: &["--source", "--sql-store"],
        stdin: false,
        fields: "",
        example: "ont index --source task_states",
    },
    Spec {
        command: Search,
        words: &["search"],
        files: &[0],
        form: "search",
        options: &["--sql-store", "--door-assertion-fd"],
        stdin: true,
        fields: "op?: search|null; object_type: string; where?: filter|null; select?: [string]|null; limit?: null or integer 1-1000; continuation?: null or string from previous result. Filter: eq|ne|lt|le|gt|ge|prefix [property,value], in [property,[values]], unresolved property, all|any|none [filters]",
        example: "echo '{\"object_type\":\"task\",\"limit\":10}' | ont search",
    },
    Spec {
        command: Around,
        words: &["around"],
        files: &[0],
        form: "around",
        options: &["--sql-store", "--door-assertion-fd"],
        stdin: true,
        fields: "op?: search_around|null; from: {object_type,where?:filter}; path: 1-3 link names; limit?: 1-1000 (default 100)",
        example: "echo '{\"from\":{\"object_type\":\"hold\"},\"path\":[\"task\"]}' | ont around",
    },
    Spec {
        command: Aggregate,
        words: &["aggregate"],
        files: &[0],
        form: "aggregate",
        options: &["--sql-store", "--door-assertion-fd"],
        stdin: true,
        fields: "op?: aggregate|null; object_type; where?:filter; group_by: 0-2 properties; metrics: [count] only; requires derive; --sql-store: 1-4 metrics, sum|min|max|avg, ref and day|month keys",
        example: "echo '{\"object_type\":\"hold\",\"group_by\":[\"status\"],\"metrics\":[\"count\"]}' | ont aggregate",
    },
    Spec {
        command: Log,
        words: &["log"],
        files: &[0],
        form: "log",
        options: &["--sql-store", "--door-assertion-fd"],
        stdin: true,
        fields: "outcome?: applied|refused; action_type?; since?,until?: UTC; actor?: object; actor_trust?: uid|door|self_reported; parameters?: bool; limit?: 1-1000; continuation?; --sql-store: object?, action_id?, domain?, basis?: bool, head_seq?: bool",
        example: "echo {} | ont log",
    },
    Spec {
        command: Read,
        words: &["read"],
        files: &[0],
        form: "read",
        options: &["--sql-store", "--door-assertion-fd"],
        stdin: true,
        fields: "domain; reads: 1-32 {op:get|search|log,request}|{op:fn,name,request}",
        example: "{\"domain\":\"d\",\"reads\":[{\"op\":\"log\",\"request\":{}}]}",
    },
    Spec {
        command: Render,
        words: &["render"],
        files: &[0],
        form: "render | render --check FILE [--expect-blocks N] | render --write FILE --section VIEW --preimage-dir DIR [--arg NAME=VALUE]...",
        options: &[
            "--check",
            "--expect-blocks",
            "--write",
            "--section",
            "--preimage-dir",
            "--arg",
            "--sql-store",
            "--door-assertion-fd",
        ],
        stdin: true,
        fields: "stdin only without options: op?: render|null; view: string from installed schema; args?: {name:string}",
        example: "ont render --check BOARD.md --expect-blocks 2",
    },
    Spec {
        command: ActionList,
        words: &["action", "list"],
        files: &[0, 1],
        form: "action list [NAME] [--full]",
        options: &["--client", "--door-assertion-fd", "--full"],
        stdin: true,
        fields: "op?: list_actions|null; domain?: string|null; no stdin with NAME (late input ignored)",
        example: "echo '{}' | ont action list",
    },
    Spec {
        command: ActionOptions,
        words: &["action", "options"],
        files: &[0],
        form: "action options",
        options: &["--client", "--sql-store", "--door-assertion-fd"],
        stdin: true,
        fields: "op?: action_options|null; id: as get; action_type?: string|null; role?: as validate",
        example: "echo '{\"id\":{\"object_type\":\"task\",\"namespace\":{\"instance\":\"local\",\"account\":\"root\"},\"native_key\":\"demo\"}}' | ont action options",
    },
    Spec {
        command: ActionValidate,
        words: &["action", "validate"],
        files: &[0],
        form: "action validate",
        options: &["--client", "--sql-store", "--door-assertion-fd"],
        stdin: true,
        fields: "op?: validate_action|null; action_type: string; parameters: object (names/types from action list); agent?,session?: null or 1-64 of [A-Za-z0-9._:-]; request_id?: null or 1-64 of [A-Za-z0-9._-]; expected?: null or [{id,revision:string}]",
        example: "echo '{\"action_type\":\"create_tag\",\"parameters\":{\"label\":\"demo\"},\"request_id\":\"demo-1\"}' | ont action validate",
    },
    Spec {
        command: ActionApply,
        words: &["action", "apply"],
        files: &[0],
        form: "action apply",
        options: &["--client", "--sql-store", "--door-assertion-fd"],
        stdin: true,
        fields: "op?: apply_action|null; action_type: string; parameters: object (action list); agent?,session?: null or 1-64 of [A-Za-z0-9._:-]; request_id?: null or 1-64 of [A-Za-z0-9._-] (reuse unchanged on retry); expected?: null or [{id,revision:string}] from validate basis; id form as get",
        example: "echo '{\"action_type\":\"create_tag\",\"parameters\":{\"label\":\"demo\"},\"request_id\":\"demo-1\"}' | ont action apply",
    },
    Spec {
        command: ActionBatch,
        words: &["action", "batch"],
        files: &[0],
        form: "action batch",
        options: &["--client", "--sql-store", "--door-assertion-fd"],
        stdin: true,
        fields: "op?: apply_batch|null; request_id: 1-64 of [A-Za-z0-9._-]; domain?,agent?,session?: as apply; actions: 1-64 of {action_type, parameters, request_id, expected?} as apply's; needs --sql-store DIR",
        example: "echo '{\"request_id\":\"b-1\",\"actions\":[{\"action_type\":\"create_tag\",\"parameters\":{\"label\":\"demo\"},\"request_id\":\"i-1\"}]}' | ont --sql-store DIR action batch",
    },
    Spec {
        command: Scenario,
        words: &["scenario"],
        files: &[0],
        form: "scenario",
        options: &["--client", "--sql-store", "--door-assertion-fd"],
        stdin: true,
        fields: "domain: string; schema?: null or candidate schema FILE; agent?,session?: as apply; steps: 1-64 of {action_type, parameters, expected?, request_id?} as apply's or {fn, args?}; all rolled back; needs --sql-store DIR",
        example: "echo '{\"domain\":\"demo\",\"steps\":[{\"action_type\":\"create_tag\",\"parameters\":{\"label\":\"demo\"}},{\"fn\":\"lookup\"}]}' | ont --sql-store DIR scenario",
    },
    Spec {
        command: Fn,
        words: &["fn"],
        files: &[1],
        form: "fn NAME [key=value]...",
        options: &["--sql-store", "--door-assertion-fd"],
        stdin: true,
        fields: "parameters?: object (functions in describe); domain?: string; no stdin with key=value (late input ignored)",
        example: "echo '{\"parameters\":{\"word\":\"demo\"}}' | ont fn lookup",
    },
    Spec {
        command: Mcp,
        words: &["mcp"],
        files: &[0],
        form: "mcp [--client NAME]",
        options: &["--client", "--sql-store"],
        stdin: false,
        fields: "newline JSON-RPC 2.0: initialize, ping, tools/list, tools/call; discover tool request fields with tools/list",
        example: "ont mcp --client codex",
    },
    Spec {
        command: Serve,
        words: &["serve"],
        files: &[0],
        form: "serve --bind ADDR:PORT [--tailscale-socket PATH] [--client NAME] [--allow-host NAME:PORT]",
        options: &[
            "--bind",
            "--tailscale-socket",
            "--client",
            "--sql-store",
            "--allow-host",
        ],
        stdin: false,
        fields: "HTTP/1.1 tailnet server: GET /healthz, POST /mcp, POST /v1/<op>",
        example: "ont serve --bind 100.64.0.1:8080",
    },
    Spec {
        command: PgCheckDdl,
        words: &["pg", "check-ddl"],
        files: &[0],
        form: "pg check-ddl [--sql-store DIR | --pg-*] [--domain NAME | --all-domains] [--expect-legacy]",
        options: &[
            "--sql-store",
            "--domain",
            "--all-domains",
            "--pg-socket-dir",
            "--pg-port",
            "--pg-database",
            "--pg-user",
            "--pg-schema",
            "--reader-role",
            "--expect-legacy",
        ],
        stdin: false,
        fields: "Read-only PG17 DDL/index/stats/ACL check",
        example: "ont pg check-ddl --sql-store DIR --domain work",
    },
    Spec {
        command: PgRefreshDdl,
        words: &["pg", "refresh-ddl"],
        files: &[0],
        form: "pg refresh-ddl [--sql-store DIR | --pg-*] [--mode phased|atomic] [--verified-backup FILE] [--dry-run]",
        options: &[
            "--sql-store",
            "--domain",
            "--all-domains",
            "--pg-socket-dir",
            "--pg-port",
            "--pg-database",
            "--pg-user",
            "--pg-schema",
            "--reader-role",
            "--mode",
            "--batch-size",
            "--batch-sleep-ms",
            "--verified-backup",
            "--allow-unverified-restore",
            "--clear-rollback-hold",
            "--lock-timeout-ms",
            "--dry-run",
        ],
        stdin: false,
        fields: "Phased online PG17 hot_fields DDL activation",
        example: "ont pg refresh-ddl --sql-store DIR --domain work --verified-backup FILE",
    },
    Spec {
        command: PgRollbackDdl,
        words: &["pg", "rollback-ddl"],
        files: &[0],
        form: "pg rollback-ddl [--sql-store DIR | --pg-*] [--target legacy-fields-v0] [--reason operator|pack-upgrade] [--dry-run]",
        options: &[
            "--sql-store",
            "--domain",
            "--all-domains",
            "--pg-socket-dir",
            "--pg-port",
            "--pg-database",
            "--pg-user",
            "--pg-schema",
            "--reader-role",
            "--target",
            "--reason",
            "--verified-backup",
            "--drop-column",
            "--lock-timeout-ms",
            "--dry-run",
        ],
        stdin: false,
        fields: "Same-version PG17 DDL rollback to legacy fields",
        example: "ont pg rollback-ddl --sql-store DIR --domain work --target legacy-fields-v0",
    },
    Spec {
        command: PgReconcileIndexes,
        words: &["pg", "reconcile-indexes"],
        files: &[0],
        form: "pg reconcile-indexes [--sql-store DIR | --pg-*] [--domain NAME | --all-domains]",
        options: &[
            "--sql-store",
            "--domain",
            "--all-domains",
            "--pg-socket-dir",
            "--pg-port",
            "--pg-database",
            "--pg-user",
            "--pg-schema",
            "--reader-role",
        ],
        stdin: false,
        fields: "Online CONCURRENTLY action_log index reconciler",
        example: "ont pg reconcile-indexes --sql-store DIR --domain work",
    },
];
pub(crate) const OPTIONS: &[(&str, &str)] = &[
    ("--store", "PATH"),
    ("--sql-store", "DIR"),
    ("--now", "U64 (requires --store or --sql-store)"),
    (
        "--client",
        "NAME: ASCII lowercase letter/digit then lowercase letters/digits/'-', 1-32 bytes",
    ),
    ("--door-assertion-fd", "FD (root-only inherited pipe/memfd)"),
    ("--bind", "ADDR:PORT (Tailscale IP only)"),
    (
        "--tailscale-socket",
        "PATH (absolute, default /run/tailscale/tailscaled.sock)",
    ),
    (
        "--allow-host",
        "NAME:PORT (another Host value ont serve answers; repeatable)",
    ),
    (
        "--source-repository",
        "OWNER/REPO: nonempty parts of ASCII letters/digits/._-",
    ),
    ("--source-commit", "40 ASCII hex (0-9, a-f, A-F)"),
    ("--from", "CHECKOUT"),
    ("--commit", "40 lowercase hex"),
    (
        "--path",
        "nonempty relative PATH without a parent (..) component",
    ),
    ("--markdown", ""),
    ("--full", ""),
    (
        "--accepted-by",
        "KEY: 1-128 of [A-Za-z0-9._:-], first alphanumeric",
    ),
    ("--source", "NAME (repeatable)"),
    ("--write", "FILE"),
    ("--check", "FILE"),
    ("--section", "VIEW"),
    ("--preimage-dir", "DIR"),
    ("--expect-blocks", "N: unsigned integer"),
    ("--arg", "NAME=VALUE (repeatable, unique names)"),
    ("--domain", "NAME"),
    ("--all-domains", ""),
    ("--pg-socket-dir", "DIR"),
    ("--pg-port", "PORT (1..=65535)"),
    ("--pg-database", "DB"),
    ("--pg-user", "USER"),
    ("--pg-schema", "SCHEMA"),
    ("--reader-role", "ROLE"),
    ("--expect-legacy", ""),
    ("--mode", "phased|atomic"),
    ("--batch-size", "N (1..=5000)"),
    ("--batch-sleep-ms", "N (0..=5000)"),
    ("--verified-backup", "MANIFEST_PATH"),
    ("--allow-unverified-restore", ""),
    ("--clear-rollback-hold", ""),
    ("--lock-timeout-ms", "N (100..=60000)"),
    ("--dry-run", ""),
    ("--target", "legacy-fields-v0"),
    ("--reason", "operator|pack-upgrade"),
    ("--drop-column", ""),
    ("--no-prune", ""),
    ("--v2-dir", "DIR"),
    ("--academy-dir", "DIR"),
    ("--shim", "PATH"),
    ("--tier2-dir", "DIR"),
    ("--version", ""),
    ("--help", ""),
    ("-h", ""),
];
pub(crate) fn option(name: &str) -> Option<&'static str> {
    OPTIONS.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}
pub(crate) fn resolve(words: &[String]) -> Result<Command, Refusal> {
    SPECS
        .iter()
        .find(|s| {
            words.starts_with(&s.words.iter().map(|w| w.to_string()).collect::<Vec<_>>())
                && (s.files.contains(&words.len().saturating_sub(s.words.len()))
                    // `fn NAME key=value ...` (`specs/ont/fn.md` R44).
                    || s.command == Fn
                        && words.len() > 2
                        && words[2..].iter().all(|w| w.contains('=')))
        })
        .map(|s| s.command)
        .ok_or_else(|| invalid("command", "a command and argument form listed by ont help"))
}
pub(crate) fn allows(command: Command, option: &str) -> bool {
    let global = if matches!(
        command,
        BackupRetireStaleV2 | PgCheckDdl | PgRefreshDdl | PgRollbackDdl | PgReconcileIndexes
    ) {
        // SF3-2: no public --now (and no --store) on ont pg commands and backup retire-stale-v2.
        matches!(option, "--version" | "--help" | "-h")
    } else {
        matches!(option, "--store" | "--now" | "--version" | "--help" | "-h")
    };
    let backup_extra = command == Backup && option == "--no-prune";
    global
        || backup_extra
        || SPECS
            .iter()
            .any(|s| s.command == command && s.options.contains(&option))
}
pub(crate) fn invalid(field: &str, rule: &str) -> Refusal {
    Refusal::input("invalid_argument", field, rule)
        .with("argument", json!(field))
        .with("hint", json!("ont help"))
}
/// The `fields` (or `form`, when the command takes no stdin JSON) hint of
/// `command` from the `ont help` table.
pub(crate) fn fields_hint(command: Command) -> String {
    let Some(spec) = SPECS.iter().find(|s| s.command == command) else {
        return "ont help".to_string();
    };
    let name = spec.words.join(" ");
    if spec.fields.is_empty() {
        format!("ont {name} --help | form: {}", spec.form)
    } else {
        format!("ont {name} --help | fields: {}", spec.fields)
    }
}
/// Attach `fields_hint(command)` to an `invalid_argument` or
/// `invalid_request` refusal when it does not already carry a more specific
/// hint.
pub(crate) fn attach_command_hint_refusal(command: Command, mut refusal: Refusal) -> Refusal {
    if matches!(refusal.code, "invalid_argument" | "invalid_request")
        && matches!(
            refusal.extra.get("hint").and_then(Value::as_str),
            None | Some("ont help")
        )
    {
        refusal
            .extra
            .insert("hint".into(), json!(fields_hint(command)));
    }
    refusal
}
pub(crate) fn attach_command_hint(command: Command, failure: Failure) -> Failure {
    match failure {
        Failure::Refused(r) => Failure::Refused(attach_command_hint_refusal(command, r)),
        other => other,
    }
}
pub(crate) fn help(words: &[String]) -> Result<Value, Refusal> {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let mut specs: Vec<_> = if !words.is_empty() {
        let exact: Vec<_> = SPECS
            .iter()
            .filter(|s| s.words == words.as_slice())
            .collect();
        if !exact.is_empty() {
            exact
        } else {
            SPECS
                .iter()
                .filter(|s| s.words.starts_with(&words))
                .collect()
        }
    } else {
        SPECS.iter().collect()
    };
    if specs.is_empty() {
        specs = SPECS
            .iter()
            .filter(|s| {
                words.starts_with(s.words)
                    && s.files.contains(&words.len().saturating_sub(s.words.len()))
            })
            .collect();
    }
    if specs.is_empty() {
        return Err(invalid("command", "a command listed by ont help"));
    }
    let commands: Vec<Value> = specs
        .iter()
        .map(|s| {
            let mut usage = json!({
                "command":s.words.join(" "),"form":s.form,"options":s.options,
                "stdin_json":s.stdin,"fields":s.fields,"example":s.example
            });
            if s.command == Describe {
                usage["notes"] = json!(
                    "{} is an index; domain or one scope (object_type, about?, action_type?, function?, view?: string|null) gives whole entries in pages (continuation?: string|null); names?: bool|null"
                );
            }
            usage
        })
        .collect();
    let options: serde_json::Map<_, _> = OPTIONS
        .iter()
        .filter(|(name, _)| words.is_empty() || specs.iter().any(|s| allows(s.command, name)))
        .map(|(n, v)| (n.to_string(), json!(v)))
        .collect();
    Ok(
        json!({"status":"ok","commands":commands,"options":options,"help":"ont help | ont --help | ont -h | ont COMMAND --help"}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn usage_and_dispatch_have_the_same_commands_and_options() {
        let help = help(&[]).unwrap_or(Value::Null);
        assert_eq!(help["commands"].as_array().map(Vec::len), Some(SPECS.len()));
        // Help text budget in bytes, raised from 5500 by 406 bytes when serve was added (2026-11-24) and by 74 bytes when --sql-store was added, and by 163 bytes when store convert was added, and by 150 bytes when aggregate and log took --sql-store, and by 93 bytes when describe, render and backup took --sql-store, and by 28 bytes when action validate and apply took --sql-store, and by 494 bytes when action batch was added, and by 13 bytes when fn took --sql-store; mcp and serve taking --sql-store (28 bytes) fit under it; and by 310 bytes when schema plan was added (the entry 196, --markdown 16, --accepted-by 68, schema install's --sql-store and --accepted-by 30), and by 494 bytes when scenario was added, and by 383 bytes when --door-assertion-fd (345) and log actor_trust (38) were added, and by 2392 bytes when pg check-ddl/refresh-ddl/rollback-ddl were added (Wave 10 Track A), and by 161 bytes when --reason and --verified-backup were added to pg rollback-ddl (Wave 10C), and by ~600 bytes when pg reconcile-indexes was added (Wave 18), and by ~550 bytes when backup retire-stale-v2 and --no-prune were added, and by 118 bytes when serve took --allow-host, and by 385 bytes when action options was added.
        assert!(
            help.to_string().len() < 11903,
            "help length {}",
            help.to_string().len()
        );
        for spec in SPECS {
            for files in spec.files {
                let mut words: Vec<String> = spec.words.iter().map(|s| s.to_string()).collect();
                words.extend((0..*files).map(|_| "FILE".to_string()));
                assert_eq!(resolve(&words).ok(), Some(spec.command));
            }
            for (option, _) in OPTIONS {
                let global = if matches!(
                    spec.command,
                    BackupRetireStaleV2
                        | PgCheckDdl
                        | PgRefreshDdl
                        | PgRollbackDdl
                        | PgReconcileIndexes
                ) {
                    // SF3-2: ont pg commands and backup retire-stale-v2 intentionally disallow --store and --now.
                    matches!(*option, "--version" | "--help" | "-h")
                } else {
                    matches!(*option, "--store" | "--now" | "--version" | "--help" | "-h")
                };
                let backup_extra = spec.command == Backup && *option == "--no-prune";
                assert_eq!(
                    allows(spec.command, option),
                    global || backup_extra || spec.options.contains(option)
                );
                assert!(help["options"].get(option).is_some());
            }
        }
        assert!(resolve(&["unknown".into()]).is_err());
        assert!(option("--unknown").is_none());
        assert_eq!(crate::input::pointer("/args", "a/b~c"), "/args/a~1b~0c");
    }
}
