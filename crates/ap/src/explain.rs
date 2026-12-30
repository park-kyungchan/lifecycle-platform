//! `ap explain <what>` (README "The explanation", `specs/ap/explain.md`): the words of a rule, where a refusal
//! code is raised, or what a name of the store is, read from Git at the commit that is installed. It asks no
//! store, no model and no network.
use crate::host::{
    Answer, Failure, Host, System, args, error, fail, id, refusal_json, say_refusal,
};
use crate::status::{cut, delivery_files, one};
use serde_json::{Map, Value, json};
use std::{cmp::Reverse, ffi::OsString, io::Write, process::ExitCode};

pub const HELP: &str = "Usage: ap explain [--here] <rule | refusal code | name>\nPrints, in at most 1.5 KB, the words of a rule (deliver R83, or specs/ap/deliver.md#R83), where a refusal code is raised and what to do next (check_not_passed), or the description, the parameters and one example of an object, action, function or view of the store (unit, set_hold, sql_open_questions). It reads the specifications and the schema of the installed commit from Git; with --here, or where nothing is installed, those of HEAD in the working directory. A name it does not know is refused with the nearest names.\n";
const SCHEMA: &str = "ontology/work.schema.json";
/// What is read, from the top of the repository wherever the call is made.
const PATHS: [&str; 3] = [
    ":/specs",
    ":/engine/specs/ont",
    ":/ontology/work.schema.json",
];
/// The bytes `git grep` may print: the files of `PATHS` are 3 MB.
const READ_LIMIT: u64 = 16_777_216;
/// The bytes of an answer.
const ANSWER: usize = 1536;
/// Codes that many rules share and none explains: a refusal with one of them names no command.
const GENERAL: [&str; 5] = [
    "usage",
    "invalid_input",
    "input_too_large",
    "io_error",
    "process_failed",
];
/// What holds names, in the order they are looked up: the member of the schema, and what one of it is.
const NAMED: [(&str, &str); 4] = [
    ("object_types", "object type"),
    ("action_types", "action"),
    ("functions", "function"),
    ("views", "view"),
];

/// One line of a specification, with its 1-based line number and the number of the rule it belongs to.
struct Line {
    path: String,
    num: usize,
    rule: Option<String>,
    text: String,
}
/// The specifications and the schema of one commit, and the words that say which.
pub struct Source {
    at: String,
    place: Option<(String, String)>,
    lines: Vec<Line>,
    schema: Value,
}
/// The number of the rule a line begins: `R83` of `- R83: ...` and of `- R83 [draft]: ...`.
fn begins(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("- ")?;
    let number = rest.split([':', ' ']).next().filter(|n| is_rule(n))?;
    let after = &rest[number.len()..];
    let after = after.strip_prefix(" [draft]").unwrap_or(after);
    after.starts_with(':').then_some(number)
}
fn is_rule(word: &str) -> bool {
    let digits = word.strip_prefix('R').unwrap_or_default();
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}
impl Source {
    /// The source made of lines `<path>NUL<text>`, as `git grep -z` prints every line of a commit after the
    /// commit's name and a colon; none without a specification or a schema.
    pub fn of(at: &str, printed: &str) -> Option<Self> {
        let (mut lines, mut schema): (Vec<Line>, String) = (vec![], String::new());
        for (path, text) in printed.lines().filter_map(|l| l.split_once('\0')) {
            let path = path.split_once(':').map_or(path, |(_, p)| p);
            if path == SCHEMA {
                schema.push_str(text);
                continue;
            }
            let before = lines.last().filter(|l| l.path == path);
            let num = before.map_or(1, |l| l.num + 1);
            let rule = match begins(text) {
                Some(number) => Some(number.to_owned()),
                None if text.trim().is_empty() || text.starts_with('#') => None,
                None => before.and_then(|l| l.rule.clone()),
            };
            let (path, text) = (path.to_owned(), text.to_owned());
            lines.push(Line {
                path,
                num,
                rule,
                text,
            });
        }
        let schema = serde_json::from_str(&schema).ok()?;
        let at = at.to_owned();
        (!lines.is_empty()).then_some(Self {
            at,
            place: None,
            lines,
            schema,
        })
    }
    fn members(&self, kind: &str) -> impl Iterator<Item = (&String, &Value)> {
        self.schema[kind].as_object().into_iter().flatten()
    }
}

/// The clone delivery works in with the commit that is installed: the one this program was built from, then, for
/// a build that names none or one the clone lacks, the one the record of the last delivery names.
fn installed(s: &impl System) -> Vec<(String, String)> {
    let files = delivery_files(s);
    let named = |v: &Option<Value>, k: &str| v.as_ref()?[k].as_str().map(str::to_owned);
    let Some(repository) = named(&files.request, "repository") else {
        return vec![];
    };
    let name = repository.rsplit('/').next().unwrap_or_default();
    let clone = format!("{}/{name}", files.state);
    let built = option_env!("AP_BUILD_REVISION").map(str::to_owned);
    [built, named(&files.record, "tip")]
        .into_iter()
        .flatten()
        .filter(|c| c.len() == 40 && c.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|commit| (clone.clone(), commit))
        .collect()
}
/// `git grep` of `words` in `PATHS` at a commit. Only the delivery clone belongs to root (`trust`).
fn grep(
    s: &mut impl System,
    (dir, commit): &(String, String),
    trust: bool,
    words: &[&str],
) -> Answer {
    let mut a = vec![];
    if trust {
        a.extend(["-c".to_owned(), format!("safe.directory={dir}")]);
    }
    a.extend(args(&[
        "--no-pager",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "grep.column=false",
        "-c",
        "grep.heading=false",
        "-c",
        "grep.break=false",
        "-c",
        "grep.patternType=basic",
        "-c",
        "grep.fallbackToNoIndex=false",
        "-C",
        dir,
        "grep",
        "--no-color",
        "--no-line-number",
        "--no-textconv",
    ]));
    a.extend(args(words));
    a.extend([commit.clone(), "--".to_owned()]);
    a.extend(args(&PATHS));
    s.call_env_limit(
        "git",
        &a,
        &Value::Null,
        10_000,
        READ_LIMIT,
        &[("GIT_NO_LAZY_FETCH", "1")],
    )
}
/// What is installed; else, or with `here`, HEAD of the repository of the working directory.
pub fn read(s: &mut impl System, here: bool) -> Result<Source, Failure> {
    let mut places = vec![];
    for (clone, commit) in if here { vec![] } else { installed(s) } {
        places.push((format!("installed {}", &commit[..8]), (clone, commit), true));
    }
    places.push((
        "HEAD here".to_owned(),
        (".".to_owned(), "HEAD".to_owned()),
        false,
    ));
    for (at, place, trust) in places {
        let Ok(reply) = grep(s, &place, trust, &["--full-name", "-z", "-e", ""]) else {
            continue;
        };
        if !reply.success {
            continue;
        }
        if let Some(mut source) = Source::of(&at, &String::from_utf8_lossy(&reply.stdout)) {
            source.place = Some(place);
            return Ok(source);
        }
    }
    Err(error("source_unreadable", "repository"))
}
/// The refusal `v` with a member `explain`, the command that explains its code, when a rule or the schema of the
/// installed commit names the code. One `git grep`, no call of the store.
pub fn pointed(s: &mut impl System, mut v: Value) -> Value {
    let code = v["error"]["code"].as_str().unwrap_or_default().to_owned();
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_';
    if code.is_empty() || GENERAL.contains(&code.as_str()) || !code.bytes().all(plain) {
        return v;
    }
    let (ticks, quotes) = (format!("`{code}`"), format!("\"{code}\""));
    for place in installed(s) {
        let found = grep(s, &place, true, &["-q", "-F", "-e", &ticks, "-e", &quotes]);
        if found.is_ok_and(|r| r.success) {
            v["error"]["explain"] = json!(format!("ap explain {code}"));
            break;
        }
    }
    v
}

enum Query {
    Rule {
        spec: Option<String>,
        number: String,
    },
    Word(String),
}
fn parse_what(what: &str) -> Result<Query, Failure> {
    let usage = || error("usage", "args");
    if what.trim().is_empty() || what.len() > 200 || what.chars().any(char::is_control) {
        return Err(usage());
    }
    let clean = what.replace(['#', '`', ','], " ");
    let words: Vec<&str> = clean.split_whitespace().collect();
    if words.is_empty() || words.iter().any(|w| w.starts_with('-')) {
        return Err(usage());
    }
    let rules: Vec<&str> = words.iter().copied().filter(|w| is_rule(w)).collect();
    match rules.as_slice() {
        [number] if words.len() <= 2 => {
            let spec = words
                .iter()
                .copied()
                .find(|w| *w != *number)
                .map(str::to_owned);
            Ok(Query::Rule {
                spec,
                number: (*number).to_owned(),
            })
        }
        [] if words.len() == 1 => {
            // `ap` and `ont` print the place of a failure after its code: `store_failure@<place>`.
            let word = words[0].split('@').next().unwrap_or_default();
            if word.is_empty() {
                return Err(usage());
            }
            Ok(Query::Word(word.to_owned()))
        }
        _ => Err(usage()),
    }
}

/// The answer for `what`: a rule, a name of the store, a refusal code, or a word of the store (a property, a value,
/// a link), looked up in this order.
pub fn explain(source: &Source, what: &str) -> Result<String, Failure> {
    match parse_what(what)? {
        Query::Rule { spec, number } => rule(source, spec.as_deref(), &number),
        Query::Word(word) => {
            for (kind, called) in NAMED {
                if let Some(t) = source.schema[kind].get(&word) {
                    return Ok(name(source, kind, called, &word, t));
                }
            }
            code(source, &word).ok_or_else(|| unknown(nearest(source, &word)))
        }
    }
}
fn unknown(nearest: Vec<String>) -> Failure {
    fail("unknown_name", "what", json!({ "nearest": nearest }))
}
/// `said` within `room` bytes, cut after a sentence where one ends in the second half.
fn within(said: &str, room: usize) -> String {
    let (head, more) = cut(said, room);
    match more {
        false => said.to_owned(),
        true => {
            let end = head
                .rfind(". ")
                .max(head.rfind(".\n"))
                .filter(|e| *e > room / 2)
                .map_or(head.len(), |e| e + 1);
            head[..end].to_owned()
        }
    }
}

/// The name of a specification as an agent writes it: `deliver` of `specs/ap/deliver.md`.
fn stem(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    file.strip_suffix(".md").unwrap_or(file)
}
/// The specifications of `ap` come before the engine's, and those before all others.
fn rank(path: &str) -> usize {
    let order = ["specs/ap/", "engine/"];
    order
        .iter()
        .position(|p| path.starts_with(p))
        .unwrap_or(order.len())
}
fn rule(source: &Source, spec: Option<&str>, number: &str) -> Result<String, Failure> {
    let of = |l: &&Line| match spec {
        None => true,
        Some(w) if w.contains('/') => l
            .path
            .trim_end_matches(".md")
            .ends_with(w.trim_end_matches(".md")),
        Some(w) => stem(&l.path) == w.trim_end_matches(".md"),
    };
    let mut starts: Vec<&Line> = (source.lines.iter().filter(of))
        .filter(|l| begins(&l.text) == Some(number))
        .collect();
    starts.sort_by_key(|l| rank(&l.path));
    let named = |l: &&Line| {
        format!(
            "{} {}",
            stem(&l.path),
            l.rule.as_deref().unwrap_or_default()
        )
    };
    let start = match (spec, starts.as_slice()) {
        (Some(_), [first, ..]) | (None, [first]) => *first,
        (None, [_, ..]) => return Err(unknown(starts.iter().take(12).map(named).collect())),
        (_, []) => {
            let mut near: Vec<&Line> = (source.lines.iter().filter(of))
                .filter(|l| begins(&l.text).is_some())
                .collect();
            let asked: i64 = number[1..].parse().unwrap_or(0);
            let far = |l: &&Line| {
                let has = l.rule.as_deref().and_then(|r| r[1..].parse::<i64>().ok());
                has.map_or(i64::MAX, |n| (n - asked).abs())
            };
            near.sort_by_key(far);
            let near: Vec<String> = near.iter().take(5).map(named).collect();
            let none = near.is_empty();
            return Err(unknown(match (none, spec) {
                (true, Some(w)) => nearest(source, w),
                _ => near,
            }));
        }
    };
    let item: Vec<&Line> = (source.lines.iter())
        .filter(|l| l.path == start.path && l.rule == start.rule)
        .collect();
    let from = item.first().map_or(start.num, |l| l.num);
    let to = item.last().map_or(from, |l| l.num);
    let said = item
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let head = format!("{}#{number} ({})\n", start.path, source.at);
    if head.len() + said.len() < ANSWER {
        return Ok(format!("{head}{said}\n"));
    }
    let range = if from == to {
        format!("{from}p")
    } else {
        format!("{from},{to}p")
    };
    let cmd = match &source.place {
        Some((dir, commit)) if dir == "." => {
            format!("git show {commit}:{} | sed -n '{range}'", start.path)
        }
        Some((dir, commit)) => {
            format!(
                "git -C {dir} show {commit}:{} | sed -n '{range}'",
                start.path
            )
        }
        None => format!("sed -n '{range}' {}", start.path),
    };
    let max_rest = format!("\n[{} more bytes: {cmd}]", said.len()).len();
    let shown = within(&said, ANSWER.saturating_sub(head.len() + max_rest + 1));
    let rest = match said.len() - shown.len() {
        0 => String::new(),
        n => format!("\n[{n} more bytes: {cmd}]"),
    };
    Ok(format!("{head}{shown}{rest}\n"))
}

/// The type of a property or parameter in a few words: the values of an enumeration, the type of a reference.
fn typed(source: &Source, t: &Value) -> String {
    if let Some(plain) = t.as_str() {
        return plain.to_owned();
    }
    if let Some(v) = t["value_type"].as_str() {
        let members = source.schema["value_types"][v]["enum"].as_array();
        let members = members.into_iter().flatten().filter_map(Value::as_str);
        let members: Vec<&str> = members.collect();
        return if members.is_empty() {
            v.to_owned()
        } else {
            members.join("|")
        };
    }
    if let Some(r) = t["ref"].as_str() {
        return format!("ref {r}");
    }
    match t["array"].is_null() {
        true => "struct".to_owned(),
        false => format!("[{}]", typed(source, &t["array"])),
    }
}
/// A value of the type for the example.
fn sample(source: &Source, t: &Value) -> Value {
    if let Some(r) = t["ref"].as_str() {
        let kind = if r == "subject" { "intent" } else { r };
        return id(kind, &format!("<{kind} key>"));
    }
    if !t["array"].is_null() {
        return json!([sample(source, &t["array"])]);
    }
    match typed(source, t).as_str() {
        "integer" => json!(1),
        "boolean" => json!(true),
        "utc_time" => json!("2026-01-31T00:00:00Z"),
        words if words.contains('|') => json!(words.split('|').next()),
        words => json!(format!("<{words}>")),
    }
}
fn required(p: &Value) -> bool {
    p["required"] == true
}
/// The roles whose grant lists the action or function `name`; none when every role may.
fn roles<'a>(source: &'a Source, list: &str, name: &str) -> Vec<&'a str> {
    let grants = source.schema["grants"].as_array().into_iter().flatten();
    let grants = grants.filter(|g| {
        g[list]
            .as_array()
            .is_some_and(|l| l.iter().any(|n| n == name))
    });
    let roles: Vec<Option<&str>> = grants.map(|g| g["role"].as_str()).collect();
    match roles.contains(&None) {
        true => vec![],
        false => roles.into_iter().flatten().collect(),
    }
}
fn name(source: &Source, kind: &str, called: &str, name: &str, t: &Value) -> String {
    let said = |v: &Value| one(v["description"].as_str().unwrap_or_default());
    let fields = match kind {
        "object_types" => &t["properties"],
        "views" => &Value::Null,
        _ => &t["parameters"],
    };
    let mut fields: Vec<(&String, &Value)> = fields.as_object().into_iter().flatten().collect();
    fields.sort_by_key(|(_, p)| Reverse(required(p)));
    let needed = || fields.iter().filter(|(_, p)| required(p));
    let given: Map<String, Value> = needed()
        .map(|(k, p)| ((*k).clone(), sample(source, &p["type"])))
        .collect();
    let mut head = format!("{name}: {called} of the store ({})\n", source.at);
    let mut foot = String::new();
    let example = match kind {
        "object_types" => {
            let state = |(k, p): &&(&String, &Value)| {
                let listed = typed(source, &p["type"]).contains('|');
                listed.then(|| json!([k, sample(source, &p["type"])]))
            };
            let mut q = json!({"object_type": name, "limit": 5});
            if let Some(eq) = needed().find_map(|f| state(&f)) {
                q["where"] = json!({ "eq": eq });
            }
            format!("ont search <<< '{q}'")
        }
        "action_types" => {
            let allowed = roles(source, "actions", name);
            let role = allowed.first().copied().unwrap_or("lead");
            let mut q = json!({"action_type": name, "request_id": "<new id>", "agent": "<name>", "role": role,
                "parameters": given});
            if q.to_string().len() > 700 {
                q["parameters"] = needed()
                    .map(|(k, _)| ((*k).clone(), json!("...")))
                    .collect();
            }
            let codes = t["submission_criteria"].as_array().into_iter().flatten();
            let codes: Vec<&str> = codes.filter_map(|c| c["code"].as_str()).collect();
            if !codes.is_empty() {
                foot = format!("refuses: {}\n", within(&codes.join(", "), 260));
            }
            if !allowed.is_empty() {
                foot.push_str(&format!("roles: {}\n", allowed.join(", ")));
            }
            format!("ont action apply <<< '{q}'")
        }
        "functions" => {
            let row = [&t["returns"]["array"]["struct"], &t["returns"]["struct"]];
            let row = row
                .into_iter()
                .filter_map(Value::as_object)
                .flat_map(Map::keys);
            let row: Vec<&str> = row.map(String::as_str).collect();
            if !row.is_empty() {
                foot = format!("answers: {}\n", within(&row.join(", "), 300));
            }
            format!("ont fn {name} <<< '{}'", json!({ "parameters": given }))
        }
        _ => {
            let columns = t["columns"].as_array().into_iter().flatten();
            let columns: Vec<&str> = columns.filter_map(|c| c["header"].as_str()).collect();
            foot = format!(
                "shows {}: {}\n",
                typed(source, &t["object_type"]),
                columns.join(", ")
            );
            let args = t["args"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str);
            let args: Map<String, Value> = args
                .map(|a| (a.to_owned(), json!(format!("<{a} key>"))))
                .collect();
            format!("ont render <<< '{}'", json!({"view": name, "args": args}))
        }
    };
    foot.push_str(&format!("example: {example}\n"));
    let room = ANSWER.saturating_sub(head.len() + foot.len() + 240);
    let about = within(&said(t), room.min(400));
    if !about.is_empty() {
        head.push_str(&format!("{about}\n"));
    }
    if fields.is_empty() {
        return head + &foot;
    }
    // The fields share what is left: the required ones first, each with a star, and the count of the rest.
    let mut list = String::new();
    let room = ANSWER.saturating_sub(head.len() + foot.len() + 80);
    for (n, (k, p)) in fields.iter().enumerate() {
        let star = if required(p) { "*" } else { "" };
        let next = format!(
            "{}{k}{star} ({})",
            if n > 0 { ", " } else { "" },
            typed(source, &p["type"])
        );
        if list.len() + next.len() > room {
            list.push_str(&format!(" and {} more: ont describe", fields.len() - n));
            break;
        }
        list.push_str(&next);
    }
    let word = if kind == "object_types" {
        "properties"
    } else {
        "parameters"
    };
    format!("{head}{word} (* required): {list}\n{foot}")
}

/// The places where the rules name `code`, the plainest first: a rule before another line, a specification of
/// `ap` or the engine before another, a clause that says who refuses it and when before one that lists it.
fn raised<'a>(source: &'a Source, code: &str) -> Vec<(&'a Line, String)> {
    const ENDS: [&str; 2] = [". ", "; "];
    const REFUSES: [&str; 5] = ["refus", "stops", "ends", "closes", "answers"];
    const DEFINES: [&str; 7] = [
        " (field", " (`", " (exit", " (detail", " unless ", " when ", " if ",
    ];
    let mut found = vec![];
    for line in &source.lines {
        let t = line.text.as_str();
        for word in [format!("`{code}`"), format!("\"{code}\"")] {
            for (at, _) in t.match_indices(&word) {
                let after = &t[at + word.len()..];
                let back = |n: usize| t.floor_char_boundary(at.saturating_sub(n));
                let from = ENDS.iter().filter_map(|e| t[..at].rfind(e)).max();
                let mut from = from.map_or(0, |i| i + 2);
                if at - from > 170 {
                    from = t[..back(170)].rfind(' ').map_or(0, |i| i + 1);
                }
                let to = ENDS.iter().filter_map(|e| after.find(e)).min();
                let to = to.unwrap_or(after.len());
                let to = if to > 260 {
                    after[..after.floor_char_boundary(260)].rfind(' ')
                } else {
                    Some(to)
                };
                let to = at + word.len() + to.unwrap_or(0);
                let refuses = REFUSES.iter().any(|w| t[back(48)..at].contains(w));
                let defines = after.trim_start_matches(',');
                let defines = DEFINES.iter().any(|w| defines.starts_with(w));
                let near = &t[from.max(back(120))..to.min(t.floor_char_boundary(at + 120))];
                let order = (
                    line.rule.is_none(),
                    rank(&line.path) > 1,
                    usize::from(!refuses) + usize::from(!defines),
                    near.matches('`').count(),
                );
                found.push((order, line, t[from..to].to_owned()));
            }
        }
    }
    found.sort_by_key(|(order, ..)| *order);
    let mut kept: Vec<(&Line, String)> = vec![];
    for (_, line, clause) in found {
        if !kept
            .iter()
            .any(|(l, _)| l.path == line.path && l.rule == line.rule)
        {
            kept.push((line, clause));
        }
    }
    kept
}
/// What the store and the rules say of a code or another word; none when neither names it.
fn code(source: &Source, word: &str) -> Option<String> {
    let mut said: Vec<String> = vec![];
    // The criteria with this code: each message once, with the actions that give it.
    let mut messages: Vec<(&str, Vec<&str>)> = vec![];
    for (action, a) in source.members("action_types") {
        for c in a["submission_criteria"].as_array().into_iter().flatten() {
            if c["code"] == word {
                let message = c["message"].as_str().unwrap_or_default();
                match messages.iter_mut().find(|(m, _)| *m == message) {
                    Some((_, by)) => by.push(action),
                    None => messages.push((message, vec![action])),
                }
            }
        }
    }
    for (message, by) in messages.iter().take(3) {
        let more = by.len().saturating_sub(4);
        let more = if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        };
        let by: Vec<&str> = by.iter().take(4).copied().collect();
        said.push(format!(
            "refused by the action {}{more}: {message}",
            by.join(", ")
        ));
    }
    let criterion = !said.is_empty();
    for (kind, t) in source.members("object_types") {
        for (property, p) in t["properties"].as_object().into_iter().flatten() {
            let about = within(&one(p["description"].as_str().unwrap_or_default()), 200);
            let of = typed(source, &p["type"]);
            if property == word {
                said.push(format!("property of {kind} ({of}): {about}"));
            } else if of.contains('|') && of.split('|').any(|m| m == word) {
                said.push(format!("value of {kind}.{property}: {about}"));
            }
        }
    }
    for (link, l) in source.members("link_types").filter(|(k, _)| *k == word) {
        said.push(format!(
            "link {link}: {}.{} -> {}",
            one(l["from"].as_str()?),
            one(l["via"].as_str()?),
            one(l["to"].as_str()?)
        ));
    }
    let known = said.len();
    if known > 5 {
        said.truncate(5);
        said.push(format!("and {} more places of the store", known - 5));
    }
    // A plain word such as `state` stands in many rules and is explained by none.
    let mut next = "ont action validate tries the corrected request and writes nothing".to_owned();
    if criterion || known == 0 || word.contains('_') {
        let rules = raised(source, word);
        for (line, clause) in rules.iter().take(if known == 0 { 3 } else { 2 }) {
            let number = line
                .rule
                .as_deref()
                .map(|r| format!("#{r}"))
                .unwrap_or_default();
            said.push(format!(
                "{}{number}: {}",
                line.path,
                clause.trim_start().trim_start_matches("- ")
            ));
        }
        if let (false, Some((line, _))) = (criterion, rules.first()) {
            next = match line.rule.as_deref() {
                Some(r) => format!("ap explain {} {r} prints the whole rule", stem(&line.path)),
                None => format!("read {}", line.path),
            };
        }
    }
    if said.is_empty() {
        return None;
    }
    let head = format!("{word} ({})\n", source.at);
    let foot = match criterion || word.contains('_') || known == 0 {
        true => format!("next: {next}\n"),
        false => String::new(),
    };
    let body = within(&said.join("\n"), ANSWER - head.len() - foot.len() - 1);
    Some(format!("{head}{body}\n{foot}"))
}

/// The names, codes and specifications nearest to `word`: those that hold it, then those fewest letters away.
fn nearest(source: &Source, word: &str) -> Vec<String> {
    let mut all: Vec<&str> = vec![];
    for (kind, _) in NAMED {
        all.extend(source.members(kind).map(|(k, _)| k.as_str()));
    }
    for (_, a) in source.members("action_types") {
        let codes = a["submission_criteria"].as_array().into_iter().flatten();
        all.extend(codes.filter_map(|c| c["code"].as_str()));
    }
    for line in &source.lines {
        all.push(stem(&line.path));
        // Every second piece between ticks is code: the ones that look like a refusal's.
        let ticked = line.text.split('`').skip(1).step_by(2);
        all.extend(ticked.filter(|c| {
            c.contains('_')
                && c.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        }));
    }
    all.sort_unstable();
    all.dedup();
    let word = word.to_ascii_lowercase();
    let far = |n: &str| match word.len() > 2 && n.contains(&word) {
        true => 1,
        false => distance(&word, n),
    };
    let mut all: Vec<(usize, &str)> = all.into_iter().map(|n| (far(n), n)).collect();
    all.sort_unstable();
    all.into_iter().take(5).map(|(_, n)| n.to_owned()).collect()
}
/// The letters to change, add or drop to make `a` of `b`.
fn distance(a: &str, b: &str) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.bytes().enumerate() {
        let mut corner = row[0];
        row[0] = i + 1;
        for (j, y) in b.bytes().enumerate() {
            let changed = corner + usize::from(x != y);
            corner = row[j + 1];
            row[j + 1] = changed.min(corner + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

pub fn cli(argv: &[OsString]) -> ExitCode {
    let mut words: Vec<&str> = argv.iter().map(|a| a.to_str().unwrap_or("-")).collect();
    let here = words.first() == Some(&"--here");
    if here {
        words.remove(0);
    }
    let what = words.join(" ");
    let bad =
        words.iter().any(|w| w.is_empty() || w.starts_with('-')) || parse_what(&what).is_err();
    let answer = match bad {
        true => Err(error("usage", "args")),
        false => read(&mut Host, here).and_then(|source| explain(&source, &what)),
    };
    let (written, status) = match answer {
        Ok(text) => (std::io::stdout().write_all(text.as_bytes()), 0),
        Err(f) => (say_refusal(refusal_json(&f)), 2),
    };
    ExitCode::from(if written.is_ok() { status } else { 4 })
}
