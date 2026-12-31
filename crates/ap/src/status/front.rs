//! The brief of a session (`specs/ap/status.md` R63, R64): where it stands, what is half done, what comes next, what
//! must not happen and the owner's last words here, in at most `BRIEF_BYTES` bytes. It writes nothing.
use super::{any, cut, epoch, eq, one, sort_findings, sort_holds, text, utc};
use crate::host::{Failure, Host, System, error};
use crate::programs::{self, Program, Table, within};
use crate::store::{self, Found, at};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

const BRIEF_BYTES: usize = 1_500;
/// Holds shown one by one; over it the newest, and a line that counts the older ones.
const HOLDS: usize = 6;
/// How far back his last words are read.
const WORDS_DAYS: u64 = 3;
/// The bound of a read the brief may do without, and the time in which a new look at a worktree may begin.
const SPARE_MS: u64 = 4_000;
const LOOKS: Duration = Duration::from_millis(2_000);
const GIT_MS: u64 = 1_000;
const HANDS: usize = 8;
const NO_NEXT_STEP: &str = "none recorded; write it with ap intent, op note";
/// What `ap-census` writes once a day, the unit that runs it, and the age from which the brief calls it old.
const CENSUS: &str = "/var/lib/agent-platform/place/census.json";
const CENSUS_UNIT: &str = "/etc/systemd/system/ap-place.service";
const CENSUS_HOURS: u64 = 36;
const CENSUS_ROW: [&str; 9] = [
    "kind", "path", "program", "ends", "files", "rise", "mb", "since", "why",
];

/// One line of `raw` with control characters replaced by spaces, cut to at most `max` bytes
/// (ending with `...` when cut and `max >= 3`).
fn clip_line(raw: &str, max: usize) -> String {
    let clean = one(raw);
    let (head, was_cut) = cut(&clean, max);
    if was_cut && max >= 3 {
        format!("{}...", cut(&clean, max - 3).0)
    } else {
        head.to_owned()
    }
}

/// The line of `notes` with the label `label` and a colon, or the next line with words after a bare label.
fn labelled<'a>(notes: &'a str, label: &str) -> Option<&'a str> {
    let mut lines = notes.lines().map(str::trim);
    let named = |l: &'a str| {
        let (word, rest) = l.split_once(':')?;
        word.trim().eq_ignore_ascii_case(label).then(|| rest.trim())
    };
    let rest = lines.find_map(named)?;
    match rest.is_empty() {
        true => lines.find(|l| !l.is_empty()),
        false => Some(rest),
    }
}
/// The next step of an intent: its line `next:`, else the first line with words.
fn next_step(notes: &str) -> &str {
    let first = || notes.lines().map(str::trim).find(|l| !l.is_empty());
    let bare = |l: &&str| !l.trim_end_matches(':').eq_ignore_ascii_case("next");
    labelled(notes, "next")
        .or_else(|| first().filter(bare))
        .unwrap_or(NO_NEXT_STEP)
}

/// Pieces of work that do not depend on each other: on the host several at once, on a test's port one after the other.
trait Work: Sync {
    type Out: Send;
    fn one(&self, s: &mut impl System, i: usize) -> Self::Out;
}
fn all<W: Work, S: System>(
    s: &mut impl System,
    another: Option<&(impl Fn() -> S + Sync)>,
    work: &W,
    n: usize,
) -> Vec<W::Out> {
    let Some(another) = another else {
        return (0..n).map(|i| work.one(s, i)).collect();
    };
    let next = AtomicUsize::new(0);
    let hand = || {
        let mut mine = vec![];
        let mut s = another();
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= n {
                return mine;
            }
            mine.push((i, work.one(&mut s, i)));
        }
    };
    let mut done: Vec<(usize, W::Out)> = std::thread::scope(|scope| {
        let hands: Vec<_> = (0..n.min(HANDS)).map(|_| scope.spawn(hand)).collect();
        let ended = hands.into_iter().map(|h| h.join());
        ended
            .flat_map(|r| r.unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    });
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, out)| out).collect()
}

/// One list of the store: its type, the name a failure gives it, the filter, the properties, and whether the brief
/// may do without it.
struct Ask {
    kind: &'static str,
    name: &'static str,
    filter: Vec<Value>,
    select: &'static [&'static str],
    spare: bool,
}
/// The store, the lists, and whether a hook waits: then every list is asked once, within `SPARE_MS`.
struct Asks<'a>(Option<&'a str>, Vec<Ask>, bool);
/// The rows, and whether there are more.
type Rows = Result<(Vec<Found>, bool), Failure>;
impl Work for Asks<'_> {
    type Out = Rows;
    fn one(&self, s: &mut impl System, i: usize) -> Rows {
        let a = &self.1[i];
        let filter = a.filter.clone();
        if a.spare || self.2 {
            let page = store::one_page(s, self.0, a.kind, filter, a.select, SPARE_MS);
            let (rows, qualified, more) = at(page, a.name)?;
            if !a.spare && (!qualified || more) {
                return Err(error("store_answer_unqualified", a.name));
            }
            return Ok((rows, more));
        }
        let page = store::BULK_PAGE;
        let rows = store::search_selected(s, self.0, a.kind, filter, a.select, page);
        at(rows, a.name).map(|rows| (rows, false))
    }
}
fn asks(now: u64) -> Vec<Ask> {
    let ask = |kind, name, filter, select, spare| Ask {
        kind,
        name,
        filter,
        select,
        spare,
    };
    let since = utc(now.saturating_sub(WORDS_DAYS * super::DAY));
    let current = || eq("status", "current");
    vec![
        ask(
            "hold",
            "holds",
            vec![eq("status", "active")],
            &["effect", "until", "set_at"],
            false,
        ),
        ask(
            "intent",
            "intents",
            vec![any("status", &["draft", "assumed", "confirmed"])],
            &[
                "status",
                "directory",
                "amended_at",
                "noted_at",
                "notes",
                "lead_session",
            ],
            false,
        ),
        ask(
            "unit",
            "units",
            vec![any("state", &["stopped", "accepted"])],
            &["intent", "state", "class", "head", "approved_head"],
            false,
        ),
        ask(
            "question",
            "questions",
            vec![eq("state", "open"), eq("to", "user")],
            &["intent"],
            false,
        ),
        ask(
            "finding",
            "findings",
            vec![eq("state", "open"), eq("severity", "urgent")],
            &["severity", "summary", "last_seen_at"],
            false,
        ),
        ask(
            "request",
            "words",
            vec![
                current(),
                json!({"ge": ["said_at", since]}),
                json!({"eq": ["words_verified", true]}),
            ],
            &["topic", "said_at", "words", "route", "subject"],
            true,
        ),
        ask(
            "request",
            "unfiled",
            vec![current(), eq("route", "unrouted")],
            &["topic"],
            true,
        ),
    ]
}

/// The names of the directories in `dir`, in order; links are none.
fn directories(dir: &str) -> Vec<String> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut names: Vec<String> = entries
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}
/// What a look at a worktree found, as `Trees` says it.
type Seen = Option<Option<bool>>;
/// The worktrees at these paths, looked at until `LOOKS` after the start: none when there was no time, else whether
/// one holds a commit or a file that is not in `origin/main`, and none inside when Git could not say.
struct Trees<'a>(&'a [(String, String)], Instant);
impl Work for Trees<'_> {
    type Out = Seen;
    fn one(&self, s: &mut impl System, i: usize) -> Self::Out {
        if s.now().saturating_duration_since(self.1) > LOOKS {
            return None;
        }
        // Another session may work there: no lock is taken, and no program of the repository runs.
        let mut git = |rest: &[&str]| {
            let head = [
                "--no-optional-locks",
                "-C",
                &self.0[i].1,
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
            ];
            let argv: Vec<String> = head.iter().chain(rest).map(|a| (*a).to_owned()).collect();
            let r = s.call("git", &argv, &Value::Null, GIT_MS).ok()?;
            r.success.then_some(r.stdout)
        };
        let ahead = ["rev-list", "--max-count=1", "HEAD", "--not", "origin/main"];
        Some(git(&ahead).and_then(|commit| {
            if !commit.is_empty() {
                return Some(true);
            }
            git(&["status", "--porcelain"]).map(|changed| !changed.is_empty())
        }))
    }
}
/// The plans of the program `plan` (skill lead) that are out: a ledger beside a plan in `try/<outcome>/` where a
/// piece was given and the whole has not come back.
fn plans_out(s: &impl System, home: &str, now: u64) -> Vec<String> {
    let mut out = vec![];
    for outcome in directories(&format!("{home}/try")) {
        for state in directories(&format!("{home}/try/{outcome}")) {
            let Some(plan) = state.strip_suffix(".d") else {
                continue;
            };
            let base = format!("{home}/try/{outcome}");
            let Ok(ledger) = s.read(&format!("{base}/{state}/ledger.jsonl")) else {
                continue;
            };
            let events: Vec<Value> = ledger
                .split(|b| *b == b'\n')
                .filter_map(|l| serde_json::from_slice(l).ok())
                .collect();
            let checked = events.iter().rposition(|e| e["event"] == "checked");
            let since = &events[checked.unwrap_or(0)..];
            let given = since.iter().find(|e| e["event"] == "given");
            let Some(given) = given.filter(|_| !since.iter().any(|e| e["event"] == "back")) else {
                continue;
            };
            let taken: BTreeSet<&str> = events
                .iter()
                .filter(|e| e["event"] == "taken")
                .filter_map(|e| e["piece"].as_str())
                .collect();
            let whole = s.read(&format!("{base}/{plan}")).ok();
            let whole = whole.and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            let pieces = whole.and_then(|p| p["pieces"].as_array().map(Vec::len));
            let hours = now.saturating_sub(given["at"].as_f64().unwrap_or(0.0) as u64) / 3600;
            out.push(format!(
                "plan {outcome}/{} out {hours} h, {} of {} back",
                plan.trim_end_matches(".json"),
                taken.len(),
                pieces.map_or("?".to_owned(), |n| n.to_string())
            ));
        }
    }
    out
}
/// The worktrees in the homes of `here`, or of every program: the name the brief shows, and the path.
fn worktrees((here, programs): &Placed) -> Vec<(String, String)> {
    let many = here.is_none();
    let mut trees = vec![];
    for p in here
        .as_ref()
        .map_or(programs.as_slice(), std::slice::from_ref)
    {
        for name in directories(&format!("{}/wt", p.directory)) {
            let path = format!("{}/wt/{name}", p.directory);
            let shown = if many {
                format!("{}/{name}", p.name)
            } else {
                name
            };
            trees.push((shown, path));
        }
    }
    trees
}
/// What Git says of each worktree.
fn look<S: System>(
    s: &mut impl System,
    another: Option<&(impl Fn() -> S + Sync)>,
    trees: &[(String, String)],
) -> Vec<Seen> {
    let start = s.now();
    all(s, another, &Trees(trees, start), trees.len())
}
/// What is half done in `scope`: worktrees, plans that are out, units that stopped or wait.
fn half_done(
    s: &impl System,
    scope: &[Program],
    (trees, looked): (&[(String, String)], Vec<Seen>),
    units: &[&str],
    now: u64,
) -> String {
    let (mut older, mut plans) = (0, vec![]);
    for p in scope {
        let wt = |h: &String| directories(&format!("{h}/wt")).len();
        older += p.also.iter().map(wt).sum::<usize>();
        plans.extend(plans_out(s, &p.directory, now));
    }
    let mut open = vec![];
    let mut late = 0;
    for ((name, _), seen) in trees.iter().zip(looked) {
        match seen {
            Some(Some(true)) => open.push(one(name)),
            Some(None) => open.push(format!("{}?", one(name))),
            Some(Some(false)) => {}
            None => late += 1,
        }
    }
    let mut said = plans;
    if !units.is_empty() {
        said.push(format!("units stopped or waiting: {}", units.join(", ")));
    }
    if !open.is_empty() {
        said.push(format!(
            "{} of {} worktrees with work not in main ({})",
            open.len(),
            trees.len(),
            open.join(", ")
        ));
    }
    if late > 0 {
        said.push(format!("{late} worktrees not looked at"));
    }
    if older > 0 {
        said.push(format!("{older} worktrees in old homes"));
    }
    match said.is_empty() {
        true => "half done: nothing seen".to_owned(),
        false => format!("half done: {}", said.join(" | ")),
    }
}
/// The line of the daily census (R70): all of it at the desk and in the program `host`, else the rows of `program`.
/// What makes it doubtful stands first, so that a cut does not take it.
fn census(s: &impl System, program: Option<&str>, now: u64) -> Option<String> {
    let all = program.is_none_or(|p| p == "host");
    let file = s.read(CENSUS);
    let absent = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
    if file.as_ref().is_err_and(absent) {
        // Only a machine whose unit runs the census misses one.
        if !all {
            return None;
        }
        let unit = match s.read(CENSUS_UNIT) {
            Ok(unit) => unit,
            Err(e) if absent(&e) => return None,
            Err(_) => {
                return Some("census: no file, and ap-place.service cannot be read".to_owned());
            }
        };
        let runs = String::from_utf8_lossy(&unit).contains("ap-census");
        let said = "census: no file, though ap-place.service runs ap-census each day";
        return runs.then(|| said.to_owned());
    }
    let census = file.ok();
    let census = census.and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let census = census.unwrap_or_default();
    // Every member that carries a doubt or a count, in the form `ap-census` writes: half a census is none.
    let list = |member: &str| census[member].as_array().map(Vec::as_slice);
    let made = census["at"].as_str().and_then(epoch);
    let made = made.filter(|at| *at <= now + 3600);
    let (Some(made), Some(unread), Some(first), Some(rows)) =
        (made, list("unread"), list("first_day"), list("rows"))
    else {
        return all.then(|| "census: its file cannot be read".to_owned());
    };
    // A row has all nine members, and each kind its numbers: nobody measured a `new` path.
    let text = |v: &Value| v.is_string();
    let maybe = |v: &Value| v.is_null() || v.is_string();
    let whole = |r: &Value| {
        let numbers = ["files", "rise", "mb"].map(|m| r[m].is_number());
        let nulls = ["files", "rise", "mb"].map(|m| r[m].is_null());
        let kind = match r["kind"].as_str().unwrap_or_default() {
            "rises" => numbers == [true, true, true],
            "over_limit" => numbers == [true, false, true] && nulls[1],
            "first_day" => numbers == [true, false, false] && nulls[1] && nulls[2],
            "new" => nulls == [true, true, true],
            _ => false,
        };
        kind && CENSUS_ROW.iter().all(|m| r.get(m).is_some())
            && text(&r["path"])
            && text(&r["since"])
            && text(&r["why"])
            && maybe(&r["program"])
            && maybe(&r["ends"])
    };
    let names = |l: &[Value]| l.iter().all(Value::is_string);
    if !(names(unread) && names(first) && rows.iter().all(whole)) {
        return all.then(|| "census: its file cannot be read".to_owned());
    }
    let mut rows: Vec<&Value> = rows
        .iter()
        .filter(|r| r["kind"] != "first_day" && (all || r["program"].as_str() == program))
        .collect();
    let of = |kind: &str| rows.iter().filter(|r| r["kind"] == kind).count();
    let counts = [
        (of("rises"), "rise"),
        (of("new"), "new"),
        (of("over_limit"), "over limit"),
        (if all { first.len() } else { 0 }, "of the first day"),
    ];
    let counts: Vec<String> = counts
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}"))
        .collect();
    let mut doubts = vec![];
    if made < now.saturating_sub(CENSUS_HOURS * 3600) {
        doubts.push(format!("older than {CENSUS_HOURS} h: {}", utc(made)));
    }
    if !unread.is_empty() {
        doubts.push(format!("{} not read", unread.len()));
    }
    if counts.is_empty() && (doubts.is_empty() || !all) {
        return None;
    }
    // The worst: what rises most, then what is new and unmeasured, then the largest.
    let number = |r: &Value, member: &str| r[member].as_f64().unwrap_or(0.0);
    let place = |r: &Value| match (number(r, "rise") > 0.0, r["kind"] == "new") {
        (true, _) => (0, number(r, "rise")),
        (_, true) => (1, 0.0),
        _ => (2, number(r, "mb")),
    };
    rows.sort_by(|a, b| {
        let (a, b) = (place(a), place(b));
        a.0.cmp(&b.0).then(b.1.total_cmp(&a.1))
    });
    let worst: Vec<String> = rows
        .iter()
        .take(2)
        .map(|r| {
            let path = clip_line(r["path"].as_str().unwrap_or("?"), 70);
            match place(r) {
                (0, rise) => format!("{path} (+{rise:.0} files)"),
                (1, _) => format!("{path} (new)"),
                (_, mb) => format!("{path} ({mb:.0} MB)"),
            }
        })
        .collect();
    let mut said = "census".to_owned();
    if !doubts.is_empty() {
        said.push_str(&format!(" ({})", doubts.join(", ")));
    }
    said.push_str(": ");
    said.push_str(&match counts.is_empty() {
        true => "nothing named".to_owned(),
        false => counts.join(", "),
    });
    if !worst.is_empty() {
        said.push_str(&format!("; worst: {}", worst.join(", ")));
    }
    Some(clip_line(&said, 330))
}
/// The ids of the Claude Code sessions of this host whose process lives (its start time agrees).
fn living(s: &impl System) -> BTreeSet<String> {
    let Some(dir) = s.home().map(|h| h.join(".claude/sessions")) else {
        return BTreeSet::new();
    };
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| {
            let v: Value = serde_json::from_slice(&s.read(e.path().to_str()?).ok()?).ok()?;
            let start: u64 = v["procStart"].as_str()?.parse().ok()?;
            let (state, ticks) = s.proc_stat(v["pid"].as_u64()?).ok()??;
            (state != 'Z' && ticks == start).then(|| v["sessionId"].as_str().map(str::to_owned))?
        })
        .collect()
}

/// One line of the brief. When the whole is too long the lines of the lowest `rank` give way first: each down to
/// `floor` bytes, and one with floor 0 goes.
struct Line {
    rank: u8,
    floor: usize,
    text: String,
}
fn fit(mut lines: Vec<Line>, max: usize) -> Vec<String> {
    let mut order: Vec<usize> = (0..lines.len()).collect();
    order.sort_by_key(|&i| (lines[i].rank, Reverse(i)));
    let size = |lines: &[Line]| -> usize {
        let long = lines.iter().filter(|l| !l.text.is_empty());
        long.map(|l| l.text.len() + 1).sum()
    };
    for last in [false, true] {
        for &i in &order {
            let over = size(&lines).saturating_sub(max);
            if over == 0 {
                break;
            }
            let room = lines[i].text.len().saturating_sub(over);
            let least = lines[i].floor;
            lines[i].text = match last || (least == 0 && room < 60) {
                true => String::new(),
                false => clip_line(&lines[i].text, room.max(least)),
            };
        }
    }
    let kept = lines.into_iter().map(|l| l.text);
    kept.filter(|t| !t.is_empty()).collect()
}

/// An open intent taken for a program where no table names one.
fn as_program((key, i): &Found) -> Program {
    Program {
        name: key.clone(),
        directory: text(&i["directory"]).trim_end_matches('/').to_owned(),
        also: vec![],
        intent: key.clone(),
        repositories: vec![],
        data: String::new(),
    }
}
/// The program of a directory, if one has it, and all programs.
type Placed = (Option<Program>, Vec<Program>);
/// Whether `dir` is the work root or lies at the desk of the head Lead.
fn at_desk(dir: &str, work: &str) -> bool {
    dir.trim_end_matches('/') == work || within(dir, &format!("{work}/lead"))
}
/// The program of `dir` (none in the work root and at the desk of the head Lead, `lead/`), and all programs. Without
/// a row the deepest directory of an open intent decides, then the newest.
fn place(table: Option<&[Program]>, intents: &[Found], (dir, work): (&str, &str)) -> Placed {
    let mut newest: Vec<&Found> = intents.iter().collect();
    newest.sort_by_key(|(k, i)| {
        let touched = text(&i["amended_at"]).max(text(&i["noted_at"]));
        (Reverse(touched), k.as_str())
    });
    let programs = match table {
        Some(rows) => rows.to_vec(),
        None => newest.iter().take(3).map(|f| as_program(f)).collect(),
    };
    if at_desk(dir, work) {
        return (None, programs);
    }
    let named = table.and_then(|rows| programs::of(rows, dir)).cloned();
    let own = named.or_else(|| {
        let mut around: Vec<Program> = newest.into_iter().map(as_program).collect();
        around.retain(|p| within(dir, &p.directory));
        // The newest first among equals: the sort is stable.
        around.sort_by_key(|p| Reverse(p.directory.len()));
        around.into_iter().next()
    });
    (own, programs)
}

/// The brief for `directory` (none: the working directory). `gemini`: it goes to a model of Google, which gets the
/// owner's words only where the table says that no data of a person lies. A failed read of the first five lists is
/// a refusal, never "no holds"; the words and what is unfiled are left out with a line that says so. `hook`: a hook
/// waits for it, so no list may take longer than those.
pub(crate) fn brief(
    s: &mut impl System,
    store: Option<&str>,
    directory: Option<&str>,
    gemini: bool,
    hook: bool,
) -> Result<Vec<String>, Failure> {
    let dir = match directory {
        Some(d) => d.to_owned(),
        None => {
            let io = || error("io_error", "directory");
            let cwd = s.cwd().map_err(|_| io())?;
            cwd.to_str().ok_or_else(io)?.to_owned()
        }
    };
    let now = s.wall().duration_since(UNIX_EPOCH);
    let now = now.map_or(0, |d| d.as_secs());
    let host = || Host;
    let another = s.parallel_quota_probes().then_some(&host);
    let (table, broken) = match programs::read(s) {
        Table::Rows(rows) => (Some(rows), false),
        Table::Absent => (None, false),
        Table::Broken => (None, true),
    };
    let work = s.work_root().to_string_lossy().into_owned();
    // Where the table alone settles the place, Git is asked together with the store, not after it.
    let settled = table.as_deref().map(|t| place(Some(t), &[], (&dir, &work)));
    let settled = settled.filter(|(own, _)| own.is_some() || at_desk(&dir, &work));
    let early = settled.as_ref().map(worktrees);
    let asked = Asks(store, asks(now), hook);
    let (answers, looked) = match (another, &early) {
        (Some(host), Some(trees)) => std::thread::scope(|scope| {
            let looks = scope.spawn(|| look(&mut host(), another, trees));
            let answers = all(s, another, &asked, asked.1.len());
            let looked = looks.join();
            let looked = looked.unwrap_or_else(|e| std::panic::resume_unwind(e));
            (answers, Some(looked))
        }),
        _ => (all(s, another, &asked, asked.1.len()), None),
    };
    let mut answers = answers.into_iter();
    let mut next = || answers.next().unwrap_or(Ok((vec![], false)));
    let (mut holds, intents, units) = (next()?.0, next()?.0, next()?.0);
    let (questions, mut urgent) = (next()?.0, next()?.0);
    let (words, unfiled) = (next(), next());

    let placed = settled.unwrap_or_else(|| place(table.as_deref(), &intents, (&dir, &work)));
    let trees = early.unwrap_or_else(|| worktrees(&placed));
    let looked = looked.unwrap_or_else(|| look(s, another, &trees));
    let (here, programs) = placed;
    let mut lines: Vec<Line> = vec![];
    let mut add = |rank: u8, floor: usize, text: String| lines.push(Line { rank, floor, text });

    let running = living(s);
    let intent = |key: &str| intents.iter().find(|(k, _)| k == key).map(|(_, i)| i);
    // Among many programs only a Lead that lives is named.
    let state = |key: &str| {
        let Some(i) = intent(key) else {
            return "not open".to_owned();
        };
        let lead = i["lead_session"].as_str();
        let alive = lead.is_some_and(|l| running.contains(l));
        let lead = match (lead.map(|l| cut(l, 8).0), alive) {
            (Some(l), true) => format!(", lead {l} alive"),
            _ if here.is_none() => String::new(),
            (Some(l), false) => format!(", lead {l} not running here"),
            (None, _) => ", no lead".to_owned(),
        };
        format!("{}{lead}", text(&i["status"]))
    };
    let notes = |p: &Program| intent(&p.intent).map_or("", |i| text(&i["notes"]));
    let of = |f: &Value| {
        f["intent"]["native_key"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    match &here {
        Some(p) => {
            let mut said = format!(
                "program: {} | intent {} ({})",
                p.name,
                p.intent,
                state(&p.intent)
            );
            if !p.repositories.is_empty() {
                said.push_str(&format!(" | repositories: {}", p.repositories.join(", ")));
            }
            add(9, 80, one(&said));
        }
        None => {
            let names: Vec<&str> = programs.iter().map(|p| p.name.as_str()).collect();
            let what = if table.is_some() {
                "programs"
            } else {
                "newest open intents"
            };
            add(
                9,
                80,
                one(&format!("no program here; {what}: {}", names.join(", "))),
            );
        }
    }
    if broken {
        let said = "the table of programs cannot be read: nothing is filed by itself";
        add(8, 40, said.to_owned());
    }
    let scope = here
        .as_ref()
        .map_or(programs.as_slice(), std::slice::from_ref);
    // As `unit_accepted` of the wait: a contract or an effect whose head nobody approved.
    let waits = |u: &Value| {
        let by_word = u["class"] == "contract" || u["class"] == "effect";
        let approved = u["approved_head"].as_str().filter(|h| !h.is_empty());
        u["state"] == "accepted"
            && by_word
            && (approved.is_none() || approved != u["head"].as_str())
    };
    let (waiting, stopped): (Vec<&Found>, Vec<&Found>) = units
        .iter()
        .filter(|(_, u)| here.as_ref().is_none_or(|p| of(u) == p.intent))
        .partition(|(_, u)| waits(u));
    if !waiting.is_empty() {
        let head = |u: &Value| cut(u["head"].as_str().unwrap_or("-"), 7).0.to_owned();
        let each: Vec<String> = waiting
            .iter()
            .map(|(k, u)| format!("{k} of {}", head(u)))
            .collect();
        let said = format!(
            "waits for approval ({}): {}",
            waiting.len(),
            each.join(", ")
        );
        add(9, 60, clip_line(&said, 200));
    }
    let stopped: Vec<&str> = stopped.iter().map(|(k, _)| k.as_str()).collect();
    let half = half_done(s, scope, (&trees, looked), &stopped, now);
    add(7, 90, clip_line(&half, 300));
    for p in scope {
        let step = next_step(notes(p));
        add(
            8,
            75,
            match &here {
                Some(_) => clip_line(&format!("next: {step}"), 300),
                None => clip_line(
                    &format!("{} ({}) next: {step}", p.name, state(&p.intent)),
                    190,
                ),
            },
        );
        if let Some(due) = labelled(notes(p), "due") {
            let whose = if here.is_some() { "" } else { p.name.as_str() };
            add(
                7,
                0,
                clip_line(&format!("due: {whose} {due}").replace(":  ", ": "), 120),
            );
        }
    }

    sort_holds(&mut holds);
    let older = holds.len().saturating_sub(HOLDS);
    if holds.is_empty() {
        add(10, 28, "must not: no hold is active".to_owned());
    }
    if older > 0 {
        // Not `--text`, which cuts its list of holds.
        let said = format!(
            "must not: {older} older holds, read each before you act: member holds of ap status --all (long: into a file)"
        );
        add(10, said.len(), said);
    }
    for (_, h) in &holds[older..] {
        let effect = one(text(&h["effect"]));
        let until = clip_line(text(&h["until"]), 40);
        let effect = clip_line(effect.trim_end_matches('.'), 150);
        add(10, 80, format!("must not (until: {until}): {effect}"));
    }
    if let Some(p) = &here {
        // The home the session stands in says it, else the program's own.
        let around = p.homes().filter(|h| within(&dir, h));
        let rule = around.chain([p.directory.as_str()]).find_map(|h| {
            let file = s.read(&format!("{h}/AGENTS.md")).ok()?;
            let file = String::from_utf8(file).ok()?;
            let rule = file.lines().find_map(|l| l.strip_prefix("- Must not:"));
            rule.map(|r| r.trim().to_owned())
        });
        if let Some(rule) = rule {
            add(3, 0, clip_line(&format!("must not here: {rule}"), 330));
        }
    }
    urgent.retain(|(_, f)| f["severity"] == "urgent");
    sort_findings(&mut urgent);
    for (k, f) in urgent.iter().take(2) {
        add(
            8,
            60,
            clip_line(&format!("urgent {k}: {}", text(&f["summary"])), 160),
        );
    }
    if urgent.len() > 2 {
        add(
            8,
            0,
            format!(
                "urgent: {} more: member findings of ap status --all",
                urgent.len() - 2
            ),
        );
    }
    if !questions.is_empty() {
        let mine = |p: &Program| questions.iter().filter(|(_, q)| of(q) == p.intent).count();
        let mine = here
            .as_ref()
            .map_or(String::new(), |p| format!(", {} of this program", mine(p)));
        let count = format!(
            "questions that wait for the owner: {}{mine}",
            questions.len()
        );
        // At the desk the count stays, whatever else gives way; the call may be cut.
        let (rank, floor) = match here {
            None => (9, count.len() + " (...".len()),
            Some(_) => (4, 0),
        };
        let said = format!("{count} (ont fn sql_open_questions to=user)");
        add(rank, floor, said);
    }

    // What the hook writes as topic: the first directory below the work root, or `work` for the root itself.
    let below = |h: &str| h.strip_prefix(&format!("{work}/")).map(str::to_owned);
    let topics: Vec<String> = match &here {
        Some(p) => p
            .homes()
            .filter_map(below)
            .filter(|t| t != "lead")
            .collect(),
        None => vec!["work".to_owned(), "lead".to_owned()],
    };
    let typed_here = |r: &Value| topics.iter().any(|t| r["topic"] == **t);
    let subject = here.as_ref().map(|p| p.intent.as_str());
    let filed_here = |r: &Value| {
        let to = &r["subject"];
        to["object_type"] == "intent" && subject.is_some_and(|k| to["native_key"] == k)
    };
    if !gemini || here.as_ref().is_some_and(|p| p.data == "none") {
        match words {
            Ok((mut rows, _)) => {
                rows.retain(|(_, r)| r["route"] != "aside" && (typed_here(r) || filed_here(r)));
                rows.sort_by_key(|(k, r)| Reverse((text(&r["said_at"]).to_owned(), k.clone())));
                for (n, (_, r)) in rows.iter().take(3).enumerate() {
                    let when = text(&r["said_at"]).get(5..16).unwrap_or_default();
                    let said = clip_line(text(&r["words"]), 150);
                    let (rank, floor) = if n == 0 { (6, 60) } else { (2, 0) };
                    add(
                        rank,
                        floor,
                        format!("his words {}Z: \"{said}\"", when.replace('T', " ")),
                    );
                }
                if rows.is_empty() {
                    add(2, 0, format!("his words: none here in {WORDS_DAYS} days"));
                }
            }
            Err(_) => add(6, 30, "his words: could not be read now".to_owned()),
        }
    }
    match unfiled {
        Ok((rows, more)) => {
            let n = rows.iter().filter(|(_, r)| typed_here(r)).count();
            let more = if more { " or more" } else { "" };
            let why = match &here {
                None => format!(
                    " in work/ and lead/, {} on the host; file each: ap request, op route",
                    rows.len()
                ),
                Some(p) if intent(&p.intent).is_some_and(|i| i["status"] == "confirmed") => {
                    String::new()
                }
                Some(_) => " (the intent is not confirmed: nothing is filed by itself)".to_owned(),
            };
            if n > 0 || here.is_none() {
                // At the desk, where nothing is filed by itself, the count stays.
                let floor = if here.is_none() { 52 } else { 0 };
                add(5, floor, format!("unfiled: {n}{more}{why}"));
            }
        }
        Err(_) => add(5, 0, "unfiled: could not be counted now".to_owned()),
    }
    if here.is_none()
        && let Some(rows) = &table
    {
        let homes: BTreeSet<String> = rows
            .iter()
            .flat_map(Program::homes)
            .filter_map(below)
            .collect();
        let mut foreign: Vec<(Reverse<Option<std::time::SystemTime>>, String)> = directories(&work)
            .into_iter()
            .filter(|n| n != "lead" && !homes.contains(n))
            .map(|n| {
                let changed = std::fs::metadata(format!("{work}/{n}")).and_then(|m| m.modified());
                (Reverse(changed.ok()), one(&n))
            })
            .collect();
        foreign.sort();
        let names: Vec<&str> = foreign.iter().map(|(_, n)| n.as_str()).collect();
        if !names.is_empty() {
            let said = format!(
                "in work/ but of no program: {}, newest first: {}",
                names.len(),
                names.join(", ")
            );
            add(3, 60, clip_line(&said, 220));
        }
    }
    if let Some(said) = census(s, here.as_ref().map(|p| p.name.as_str()), now) {
        add(4, 60, said);
    }
    for said in [
        "rules: the owner's first rules bind you; read them once: ap status --rules",
        "more: ap status <key> | ap status --all --text | ap explain <word>",
    ] {
        add(9, said.len(), said.to_owned());
    }
    Ok(fit(lines, BRIEF_BYTES))
}

/// `ap status --rules`: the current principles whose `order_key` begins with `00.`, in its order, each whole.
pub(crate) fn rules(s: &mut impl System, store: Option<&str>) -> Result<Vec<String>, Failure> {
    let q = vec![eq("status", "current")];
    let cols = &["order_key", "statement"];
    let found = store::search_selected(s, store, "principle", q, cols, store::BULK_PAGE);
    let mut found = at(found, "principles")?;
    found.retain(|(_, p)| text(&p["order_key"]).starts_with("00."));
    found.sort_by_key(|(k, p)| (text(&p["order_key"]).to_owned(), k.clone()));
    let line = |(k, p): &Found| {
        let (order, said) = (text(&p["order_key"]), text(&p["statement"]));
        one(&format!("{order} {k}: {said}"))
    };
    let mut out = vec!["first rules:".to_owned()];
    out.extend(found.iter().map(line));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::Answer;
    use std::sync::Barrier;

    struct Port;
    impl System for Port {
        fn call(&mut self, _: &str, _: &[String], _: &Value, _: u64) -> Answer {
            Err(error("process_failed", "none"))
        }
    }
    /// Each piece waits for a second one that runs at the same time.
    struct Pairs(Barrier);
    impl Work for Pairs {
        type Out = usize;
        fn one(&self, _: &mut impl System, i: usize) -> usize {
            self.0.wait();
            i
        }
    }
    #[test]
    fn pieces_run_at_the_same_time_and_answer_in_their_order() {
        let pairs = Pairs(Barrier::new(2));
        let another = || Port;
        assert_eq!(
            all(&mut Port, Some(&another), &pairs, 6),
            [0, 1, 2, 3, 4, 5]
        );
    }
}
