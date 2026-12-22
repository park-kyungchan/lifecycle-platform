use std::io::{self, Write};
use std::process::ExitCode;

use serde::Serialize;

const HELP: &str = "Usage: ap <verb> [< request.json]\n";
/// Every verb the dispatch below knows: the verb, its request form, the heading of the section of
/// `crates/ap/README.md` that documents it. `ap --help` prints one line of this table per verb.
const VERBS: [(&str, &str, &str); 24] = [
    ("version", "version | --version", "The older verbs"),
    ("run", "run < request.json", "One stage"),
    ("gate", "gate < request.json", "The gate"),
    (
        "review",
        "review <start|close|revoke> < request.json",
        "One review",
    ),
    (
        "unit",
        "unit < request.json | unit add|amend|ready|drop|done [--store <path>] < request.json | unit defer|undefer|used [--store <path>] < request.json | unit ready <key> [--store <path>] [--session <id>] [--agent <name>] | unit done <key> --evidence <text> [--store <path>] [--session <id>] [--agent <name>] | unit used <key> --evidence <text> [--store <path>] [--session <id>] [--agent <name>] | unit page <key> [--for implementer|verifier|reviewer] [--digest] [--store <path>] | unit review [--store <path>] < request.json | unit review <key>|--intent <intent> [--store <path>] [--session <id>] [--agent <name>] [--again <reason>] | unit run <key> [--store <path>] | unit write <key> [--store <path>] | unit approve|reject [--store <path>] < request.json | unit approve <key> --head <hex> --reason <text> [--store <path>] [--session <id>] [--agent <name>]",
        "One unit",
    ),
    (
        "deliver",
        "deliver [check|plan] < request.json | deliver accepts --clone <dir> <commit>",
        "Delivery",
    ),
    (
        "request",
        "request [--store <path>] [--text] < request.json",
        "One request",
    ),
    (
        "intent",
        "intent [--store <path>] [--text] < request.json, or ap intent check-design [--strict] <absolute path>",
        "One intent",
    ),
    (
        "status",
        "status [--store <path>], or ap status --brief [<intent>] [--directory <absolute path>] [--store <path>], or ap status <key> [--requests | --full] [--text] [--store <path>], or ap status --all [--text] [--store <path>], or ap status --sql-brief [--text] [--store <path>], or ap status --wait <intent> [--timeout <seconds>] [--since-seq <seq>] [--store <path>], or ap status --indicators [<intent>] [--text] [--store <path>], or ap status --quota [--text]",
        "The status",
    ),
    (
        "explain",
        "explain [--here] <rule | refusal code | name>",
        "The explanation",
    ),
    ("work", "work [--store <path>]", "The dispatch pass"),
    ("policy", "policy check [<file>]", "The policy check"),
    (
        "watch",
        "watch [--read-settings | --feed-quota | --record-login --totp-file <path> [--replace]]",
        "The watch",
    ),
    (
        "check",
        "check <dir> [--timeout <seconds>] [--reason <text>] [--no-wait] [--here] [-- <command> [<arg>...]]",
        "One check",
    ),
    ("fn", "fn <name> < request.json", "The door"),
    ("hook", "hook pre-commit", "The door"),
    (
        "door",
        "door serve [--socket <path>] [--state-dir <dir>] [--store-dir <dir>] [--log <path>]",
        "The door",
    ),
    (
        "measure",
        "measure sessions [--since <YYYY-MM-DD>] [--accounts <dir>]... [--work-root <dir>] [--platforms-root <dir>] [--stage-dir <dir>]... [--prices <file>] [--store <path>], or ap measure routing [--day <YYYY-MM-DD>] [--store <path>], or ap measure catalog [--since <YYYY-MM-DD>] [--records <dir>]... [--store <path>]",
        "Measures",
    ),
    (
        "orchestrate",
        "orchestrate <start|step|signal|emit|rule|tick|status|plan|pause|disable|resume|run|set-coalesce> [--state-dir <dir>] [--store <dir>]",
        "Orchestrator",
    ),
    (
        "evolve",
        "evolve --target <path> --goal <reduce_cost|improve_accuracy|reduce_latency> --suite <runner_path> [--candidate <path>] [--max-iterations <1..5>] [--record] [--store <path>]",
        "Evolve",
    ),
    (
        "merge",
        "merge request|run|status|withdraw|approve",
        "The merge train",
    ),
    (
        "wave",
        "wave brief <wave> [--store <path>] [--text] | wave plan <wave> <plan-file> [--store <path>] [--session <id>] [--agent <name>] [--dry-run] [--write]",
        "Waves",
    ),
    (
        "program",
        "program status [--store <path>] [--text]",
        "The program",
    ),
    (
        "lead",
        "lead start --cli <claude|agy> --model <model> --wave <wave> [--account <dir>] [--role <execution_lead|exception_lead|program_lead>] [--minutes <1-60>] [--dry-run] [--store <path>] [--policy <file>]",
        "Leads",
    ),
];
fn verb_line(verb: &str, form: &str, heading: &str) -> String {
    format!("  {verb}: ap {form} (README \"{heading}\")\n")
}
const RUN_HELP: &str = "Usage: ap run < request.json\nOne headless Claude Code stage in a transient scope of agents.slice; one record <out>.run.json.\n";
const GATE_HELP: &str = "Usage: ap gate < request.json\nWaits on a pull request's head for its required checks, and for an automatic review when the request names its reviewer; one JSON answer.\n";
const UNIT_HELP: &str = "Usage: ap unit < request.json\n       ap unit add|amend|ready|drop|done [--store <path>] < request.json\n       ap unit defer|undefer|used [--store <path>] < request.json\n       ap unit ready <key> [--store <path>] [--session <id>] [--agent <name>]\n       ap unit done <key> --evidence <text> [--store <path>] [--session <id>] [--agent <name>]\n       ap unit used <key> --evidence <text> [--store <path>] [--session <id>] [--agent <name>]\n       ap unit page <key> [--for implementer|verifier|reviewer] [--digest] [--store <path>]\n       ap unit review [--store <path>] < request.json\n       ap unit review <key>|--intent <intent> [--store <path>] [--session <id>] [--agent <name>] [--again <reason>]\n       ap unit run <key> [--store <path>]\n       ap unit write <key> [--store <path>]\n       ap unit approve|reject [--store <path>] < request.json\n       ap unit approve <key> --head <hex> --reason <text> [--store <path>] [--session <id>] [--agent <name>]\nWith a request on standard input that has the member case, one case call: a past unit run again in a copy of its base and judged by its accepted tests; one record <out>.unit.json (README \"One case\").\nadd, amend, ready, drop and done write the unit's page or state as an object of the store (done closes a non-repository or host effect unit with evidence; ready runs its acceptance checks on the base); defer and undefer record the user's deferral of a unit and its end, used the first real use of a merged or done unit's result; page prints the rendered page, or with --digest its SHA-256; review has the page of a unit or the plan of an intent reviewed by a fresh session and records the review; run drives one unit of the store to stopped, accepted or merged, its repairs and updates inside, and removes the worktree of an ended unit; approve and reject record the Lead's word on an accepted unit; write has a fresh session write the page of a draft unit inside its write set, applies it as amend does and has it reviewed. The forms with a key read no standard input: the session is --session, else AP_SESSION_ID, else CLAUDE_CODE_SESSION_ID, else AGY_CONVERSATION_ID; the agent --agent, else lead; the request id is drawn anew; review chooses itself whether a look resumes the newest closed review's session or a new session gets the earlier reports; approve takes 7 to 40 hex digits of the head (README \"The unit object\", \"The page writer\").\n";
const DELIVER_HELP: &str = "Usage: ap deliver [check|plan] < request.json\n       ap deliver accepts --clone <dir> <commit>\nInstalls the accepted tip of main (ap and content) and records the attempt in the store; one JSON record. With check it only checks the request and prints {\"status\":\"ok\"} or the refusal record; it writes nothing. With plan it evaluates Apollo release constraints, spoke connectivity and optional post-install health probes and prints one ReleasePlan JSON record. With accepts it runs the pinned merge-tree test for one commit of <dir> and prints {\"commit\",\"tree\"} without reading standard input or the store.\n";
const INTENT_HELP: &str = "Usage: ap intent [--store <path>] [--text] < request.json\n       ap intent check-design [--strict] <absolute path>\nDrafts, amends, clarifies, leads, confirms and closes the intent of an objective with its success criteria, names its design record, or shows it; one JSON answer. The op design of an intent of the lane objective (a unit of that lane, or no unit yet) reads the design file and refuses it without a section ## Ontology of the fixed form (design_ontology_missing, design_ontology_malformed, design_unreadable). check-design reads that one file only, with no standard input, store or write, and prints {\"status\":\"ok\",\"path\",\"ontology\":\"table\"|\"none\",\"rows\",\"null_hypothesis\":{\"ok\", \"code\", ...},\"warnings\":[...]} with exit 0 (default warns on missing/malformed ## Null Hypothesis / ## Alternatives; --strict exits 2 with design_null_hypothesis_*), or {\"status\":<code>,\"field\",\"detail\"} with exit 2.\n";
const STATUS_HELP: &str = "Usage: ap status [--store <path>]\n       ap status --brief [<intent>] [--directory <absolute path>] [--store <path>]\n       ap status <key> [--requests | --full] [--text] [--store <path>]\n       ap status --all [--text] [--store <path>]\n       ap status --wait <intent> [--timeout <seconds>] [--since-seq <seq>] [--store <path>]\n       ap status --wait --pr <n> [--repo <repository>] [--installed] [--timeout <seconds>] [--store <path>]\n       ap status --sql-brief [--text] [--store <path>]\n       ap status --indicators [<intent>] [--text] [--store <path>]\n       ap status --quota [--text]\nWithout an argument, as with --brief alone, it prints what to do next in at most 2 KB from one call of the store: the next step of each open intent (those of the task directory first), what waits for the owner, what is broken, the active holds, what is installed, and what was left out. --brief <intent> prints one intent in at most 40 short lines. A key prints one intent (with the newest five requests, or all of them with --requests) or one unit (short, or with every property with --full). --all prints everything that is asked, planned, running, waiting and broken. --wait returns, in one JSON answer, when a unit of the intent needs the Lead (unit_accepted, unit_stopped, unit_idle), a finding of severity act or urgent opens, every unit has ended, or the timeout (30 to 86400 seconds, default 14400) passes; with --since-seq <seq> it polls every 5 seconds and also wakes with seq_advanced when head_seq advances past <seq>; with --pr it returns when the pull request landed or was refused. --sql-brief prints routing, write-set overlaps, the queue of ready units and service health. --indicators prints, for each merged unit, its minutes from the first start to the merge, review rounds, repairs, first verdict, stop causes and tokens by role, and their medians. --quota prints what each configured account has left, from one reading that all callers share and that is made again when it is two minutes old; with --text in one short line per account, with the time to the reset and whether the present pace reaches the limit first. It reads only. What a word means: ap explain <word>.\n";
const WORK_HELP: &str = "Usage: ap work [--store <path>]\nOne dispatch pass: starts each unit of the store that may start now as a run of ap unit run in a transient unit of the service manager, and notes on every ready unit that does not start what it waits on; one JSON answer.\n";
const POLICY_HELP: &str = "Usage: ap policy check [<file>]\nRuns the policy file (the given one, else AP_POLICY_FILE, else /etc/agent-platform/policy.json) through every reader ap has of it and prints {\"status\":\"ok\",...} or the first refusal with its reader; it writes nothing.\n";
const WATCH_HELP: &str = "Usage: ap watch [--read-settings | --feed-quota | --record-login --totp-file <path> [--replace]]\nOne pass of the detectors delivery, login, services, host, records, accounts, checks, runtimes and drift: opens, sees again, reopens and closes the findings of the store whose detector is watch:<name>, and prints one JSON answer. With --read-settings it runs github/apply --check under settings.lock and writes settings.json. With --feed-quota it reads live and observed account quota under quota.lock and updates credit_pool rows (quota-agy, quota-codex, quota-claude) in one ont action batch. With --record-login it records the login reading the detector login compares with (login.json) and prints it.\n";
const CHECK_HELP: &str = "Usage: ap check <dir> [--timeout <seconds>] [--reason <text>] [--no-wait] [--here] [-- <command> [<arg>...]]\nRuns a repository's check (default ./check; a given command without a shell) for the worktree <dir>: on the local PC when the policy file names it in hosts.pc and it answers, is not busy and has at least hosts.pc.min_available_mb (default 2048) MB available (the smaller of its Linux's MemAvailable and Windows' free memory). A PC that answers and cannot take the call yet is waited for within hosts.pc.slot_wait_seconds (default 180); then hosts.cloud is asked. When no worker takes the call under a policy with hosts.pc and without --here, a whole check (./check, ./check --jobs <N>, ./check all, or ./check test without --shard) is not run on this host (host not_run, exit 75); any other command runs in <dir> on this host at the lowest CPU priority and giving way to a delivery. --here runs it on this host at once. The output streams back, the exit status is the command's (124 at the timeout, 1 to 14400 seconds, default 2700; 75 when not run because no worker took a whole check or --no-wait met a busy lock), and one record line is appended to AP_CHECKS_LOG (default /var/lib/agent-platform/checks.jsonl), with what the probe read of the PC, the lowest MemAvailable of its Linux while the command ran there and the seconds a command run here waited for the host's build lock. Inside a stage with limits (AP_DOOR) every call asks the stage's door: a verifier's whole check needs --reason <text> (1 to 500 bytes, one line), else the door refuses it reason_required (exit 2, nothing runs).\n";
const ORCHESTRATE_HELP: &str = "Usage: ap orchestrate <start|step|signal|emit|rule|tick|status|plan|pause|disable|resume|run|set-coalesce> [--state-dir <dir>] [--store <dir>]\nDurable event-driven session orchestrator with WAL ledger replay deduplication, zero-compute signal suspend/rehydrate, immutable L3 session affinity, closed-effect Automate rules (notify:local -> outbox.jsonl), store-polled finding_urgent/weekly_digest events, flock-protected set-coalesce <SECONDS|default>, and read-only status (rule_runs, outbox_recent).\n";
const EVOLVE_HELP: &str = "Usage: ap evolve --target <path> --goal <reduce_cost|improve_accuracy|reduce_latency> --suite <runner_path> [--candidate <path>] [--max-iterations <1..5>] [--record] [--store <path>]\nEvaluates baseline vs candidate against a deterministic evaluation suite under a strict 1..=5 iteration cap, emitting a structured JSON Proposal (accept or reject) and optionally recording an eval_run via record_eval_run.\n";
const MERGE_HELP: &str = "Usage: ap merge request < request.json\n       ap merge run [--once]\n       ap merge status [--text]\n       ap merge withdraw < request.json\n       ap merge approve < request.json\nQueues, serves, inspects, withdraws and approves merge-train attempts on declared trunks without bypass or force push (specs/ap/merge.md).\n";
const BUILD_REVISION: &str = match option_env!("AP_BUILD_REVISION") {
    Some(value) => value,
    None => "unknown",
};

#[derive(Serialize)]
struct Failure<'a> {
    error: Detail<'a>,
}

#[derive(Serialize)]
struct Detail<'a> {
    code: &'a str,
    field: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<&'a str>,
}

fn fail(code: &str, field: &str, status: u8) -> ExitCode {
    let hint = (code == "usage").then(|| HELP.trim_end_matches('\n'));
    let value = Failure {
        error: Detail { code, field, hint },
    };
    // All diagnostics are fixed codes/selectors. Never echo input or an I/O/parser error.
    if serde_json::to_writer(io::stderr().lock(), &value).is_err()
        || io::stderr().lock().write_all(b"\n").is_err()
    {
        return ExitCode::from(4);
    }
    ExitCode::from(status)
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let Some(code) = ap::client::guard_cli(&args) {
        return code;
    }
    if args.len() == 1 && (args[0] == "--version" || args[0] == "version") {
        let line = format!("ap {} {}\n", env!("CARGO_PKG_VERSION"), BUILD_REVISION);
        return if io::stdout().lock().write_all(line.as_bytes()).is_ok() {
            ExitCode::SUCCESS
        } else {
            fail("io_error", "stdout", 4)
        };
    }
    // The verb without a help of its own (`version`) answers with its line of the table.
    if args.len() == 2
        && args[1] == "--help"
        && let Some((verb, form, heading)) = VERBS
            .iter()
            .find(|(verb, ..)| *verb == "version" && args[0] == *verb)
    {
        return match io::stdout()
            .lock()
            .write_all(verb_line(verb, form, heading).as_bytes())
        {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => fail("io_error", "stdout", 4),
        };
    }
    if args.first().is_some_and(|arg| arg == "review") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout()
                .lock()
                .write_all(b"Usage: ap review <start|close|revoke> < request.json\n")
            {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::review::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "gate") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(GATE_HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::gate::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "run") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(RUN_HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::run::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "unit") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(UNIT_HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::unit::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "request") {
        if args.len() == 2 && (args[1] == "--help" || args[1] == "help") {
            return match io::stdout().lock().write_all(ap::request::HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::request::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "intent") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(INTENT_HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::intent::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "status") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(STATUS_HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::status::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "explain") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(ap::explain::HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::explain::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "work") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(WORK_HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::work::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "policy") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(POLICY_HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::policy::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "watch") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(WATCH_HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::watch::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "check") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(CHECK_HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::check::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "fn") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(ap::door::FN_HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::door::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "hook") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout()
                .lock()
                .write_all(ap::door::HOOK_HELP.as_bytes())
            {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::door::hook_cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "door") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout()
                .lock()
                .write_all(ap::door::DOOR_HELP.as_bytes())
            {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::door::door_cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "deliver") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(DELIVER_HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::deliver::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "orchestrate") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(ORCHESTRATE_HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::orchestrate::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "evolve") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(EVOLVE_HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::evolve::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "merge") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(MERGE_HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::merge::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "wave") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(ap::wave::HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::wave::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "program") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(ap::program::HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::program::cli(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "lead") {
        if args.len() == 2 && args[1] == "--help" {
            return match io::stdout().lock().write_all(ap::lead::HELP.as_bytes()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => fail("io_error", "stdout", 4),
            };
        }
        return ap::lead::cli(&args[1..]);
    }
    // `ap measure` prints its own usage (`specs/ap/measure.md` R1).
    if args.first().is_some_and(|arg| arg == "measure") {
        return ap::measure::cli(&args[1..]);
    }
    // No argument: the function the store's engine names in the environment (`specs/ont/fn.md` R8), when `ap`
    // answers it; else the usage refusal below.
    if args.is_empty() && std::env::var_os("ONT_FN_NAME").is_some_and(|name| name == "horizon") {
        return ap::work::function();
    }
    // The functions of `ap measure` (`specs/ap/measure.md` R9 to R11): `flow` and `share` are refused there.
    if args.is_empty()
        && let Some(name) = std::env::var_os("ONT_FN_NAME")
        && let Some(name @ ("cost" | "flow" | "share")) = name.to_str()
    {
        return ap::measure::function(name);
    }
    if matches!(args.as_slice(), [first] if first == "--help" || first == "-h" || first == "help") {
        let mut text = format!("{HELP}Verbs; the section is of crates/ap/README.md:\n");
        for (verb, form, heading) in VERBS {
            text.push_str(&verb_line(verb, form, heading));
        }
        return if io::stdout().lock().write_all(text.as_bytes()).is_ok() {
            ExitCode::SUCCESS
        } else {
            fail("io_error", "stdout", 4)
        };
    }
    fail("usage", "args", 2)
}
