//! `ap status pc`: does the PC take work now (`specs/ap/status.md` R71)? It asks the PC's two doors what the placement
//! of `ap check` and `ap run` asks them and lets the same functions judge; it reads what the battery guard wrote down,
//! the reading of Windows' memory and the store, and prints plain lines, the worst first. What could not be read is
//! said, and is never taken for well. It writes nothing, and prints no text in which a login or an address can stand.
use super::{DAY, eq, text, utc};
use crate::{
    check::{self, Pc, WindowsMemoryRead},
    host::{Failure, System, fail},
    run::{self, pc as door},
    store::{self, Found},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::ErrorKind,
    net::IpAddr,
    time::{Duration, UNIX_EPOCH},
};

/// Where the battery guard keeps its files, unless `AP_BATTERY_STATE_DIR` names another directory.
const GUARD: &str = "/var/lib/agent-platform/battery-guard";
/// The guard asks every minute: after so many seconds without a question nobody watches, and after so many without an
/// answer the PC is away (`CONTACT_GAP_SECONDS` of `scripts/ap-battery-guard`).
const WATCHED: u64 = 300;
/// What the clocks of two writers on this host may differ.
const AHEAD: u64 = 60;
/// The bounds of R71: the store in all, one question to a door, and the question to this server's own network.
const STORE: Duration = Duration::from_secs(25);
const DOOR_MS: u64 = 20_000;
const HERE_MS: u64 = 5_000;
/// The orders a list names; the others are counted.
const ORDERS: usize = 10;
/// What `ap check` and `ap run` ask besides before they place work.
const NOT_ASKED: &str = "the sign-ins of the agents, the programs claude and codex, a free slot for a test, the engine and the owed patch of a worktree";
const NO_STORE: &str = "not known (the store does not answer)";
/// The one member of the answer, which the verb prints as plain lines with and without `--text`.
const MEMBER: &str = "machine";

/// The lines of an answer of this module, none for any other answer.
pub(super) fn lines_of(v: &Value) -> Option<&Vec<Value>> {
    v.as_object().filter(|o| o.len() == 1)?[MEMBER].as_array()
}

/// The answer when `key` names a machine that is answered here and that the policy has; None sends the key on to the
/// store. A policy that is there and cannot be read is a refusal: without it nobody can be asked.
pub(super) fn answer(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
) -> Result<Option<Value>, Failure> {
    if key != "pc" {
        return Ok(None);
    }
    let Some(file) = s.policy_file() else {
        return Ok(None);
    };
    let broken = |why: &str| fail("policy_invalid", "policy", json!(why));
    let bytes = match s.read(&file.to_string_lossy()) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(broken("cannot be read")),
    };
    let policy: Value = serde_json::from_slice(&bytes).map_err(|_| broken("is not JSON"))?;
    if policy["hosts"]["pc"].is_null() {
        return Ok(None);
    }
    let Some(hosts) = check::all_hosts(&policy)? else {
        return Ok(None);
    };
    Ok(Some(json!({ MEMBER: lines(s, store, &hosts.pc) })))
}

/// An absence of the PC, in seconds since 1970.
struct Gap {
    from: u64,
    to: u64,
    restarted: Option<bool>,
}
/// What the guard wrote down in `contact.json`.
struct Contact {
    asked: u64,
    /// Since when it has asked without a break.
    since: Option<u64>,
    answered: Option<u64>,
    battery: Option<u64>,
    mains: Option<bool>,
    gap: Option<Gap>,
}
/// The contact of the PC: the error is the half-sentence that says why there is none.
fn contact(s: &impl System) -> Result<Contact, &'static str> {
    let mut named = s.environment().into_iter().rev();
    let dir = named
        .find(|(k, v)| k == "AP_BATTERY_STATE_DIR" && !v.is_empty())
        .map_or_else(|| GUARD.to_owned(), |(_, v)| v);
    let bytes = s
        .read(&format!("{dir}/contact.json"))
        .map_err(|e| match e.kind() {
            ErrorKind::NotFound => "nothing is written down yet",
            _ => "what it wrote down cannot be read",
        })?;
    let v: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let when = |v: &Value| v.as_str().and_then(run::parse_rfc3339);
    let asked = when(&v["asked_at"]).ok_or("what it wrote down cannot be read")?;
    let gap = &v["last_gap"];
    Ok(Contact {
        asked,
        since: when(&v["watching_since"]),
        answered: when(&v["answered_at"]),
        battery: v["battery"].as_u64(),
        mains: v["mains"].as_bool(),
        gap: when(&gap["from"]).zip(when(&gap["to"])).map(|(from, to)| {
            let restarted = gap["restarted"].as_bool();
            Gap {
                from,
                to,
                restarted,
            }
        }),
    })
}

/// `HH:MM` in UTC, with the day before it when it is not the day of `now`.
fn clock(at: u64, now: u64) -> String {
    let t = utc(at);
    match at / DAY == now / DAY {
        true => t[11..16].to_owned(),
        false => format!("{} {}", &t[5..10], &t[11..16]),
    }
}
fn minutes(seconds: u64) -> String {
    match seconds / 60 {
        m if m < 60 => format!("{m} min"),
        m => format!("{} h {} min", m / 60, m % 60),
    }
}

/// What a door of the PC says to new work.
enum Door {
    Silent,
    /// The placement takes work there.
    Takes,
    /// What it takes none of, each with the placement's reason, and the free memory of its Linux.
    Refuses(Vec<(&'static str, &'static str)>, u64),
}
/// How the PC's side stands, as far as this server can tell.
struct Doors {
    doors: Vec<(&'static str, Door)>,
    /// No name answered although this server's own network works.
    away: bool,
    /// `tailscale` of this server does not work, so nothing was learned of the PC.
    deaf_here: bool,
}
/// The door of `ap check`: its probe, judged by its own `placement`.
fn tests_door(s: &mut impl System, pc: &Pc, windows: Option<WindowsMemoryRead>) -> Door {
    let words = check::probe_words(pc, "none");
    let said = door::call(s, &["ssh", &pc.ssh, &words], DOOR_MS);
    let Some(answer) = said.and_then(|b| check::probe_answer(&String::from_utf8_lossy(&b))) else {
        return Door::Silent;
    };
    let mut probe = answer.probe;
    if let Some(read) = windows {
        probe.note_windows(read);
    }
    match check::placement(pc, &probe) {
        Some(why) => Door::Refuses(vec![("NOTHING", why)], probe.available_mb()),
        None => Door::Takes,
    }
}
/// The door of `ap run`: its probe, judged as it judges an author and a reviewer.
fn agents_door(s: &mut impl System, pc: &Pc, windows: Option<WindowsMemoryRead>) -> Door {
    let fresh = match windows {
        Some(WindowsMemoryRead::Fresh(w)) => Some(w),
        _ => None,
    };
    let Some(r) = door::readiness(s, pc, fresh, DOOR_MS) else {
        return Door::Silent;
    };
    let refused = match (r.author, r.reviewer) {
        (Some(why), Some(same)) if why == same => vec![("NOTHING", why)],
        (author, reviewer) => {
            let author = author.map(|why| ("NO AUTHOR", why));
            let reviewer = reviewer.map(|why| ("NO REVIEWER", why));
            author.into_iter().chain(reviewer).collect()
        }
    };
    match refused.is_empty() {
        true => Door::Takes,
        false => Door::Refuses(refused, r.linux_mb),
    }
}
/// Asks each door; a name that does not answer the ping is asked no further.
fn knock(s: &mut impl System, pc: &Pc, windows: Option<WindowsMemoryRead>) -> Doors {
    let (mut doors, mut heard) = (vec![], false);
    for (name, ssh) in [
        ("tests", Some(&pc.ssh)),
        ("agents", pc.stages.as_ref().map(|t| &t.ssh)),
    ] {
        let Some(ssh) = ssh else {
            continue;
        };
        let pinged = door::pings(s, ssh);
        heard |= pinged;
        let said = match (pinged, name) {
            (false, _) => Door::Silent,
            (_, "tests") => tests_door(s, pc, windows),
            _ => agents_door(s, pc, windows),
        };
        doors.push((name, said));
    }
    // A failed ping alone does not tell a PC that is off from a network that is down here.
    let deaf_here = !heard && door::call(s, &["status", "--peers=false"], HERE_MS).is_none();
    Doors {
        doors,
        away: !heard && !deaf_here,
        deaf_here,
    }
}
/// The placement's reason in plain words, and what to do about it; a wait is no fault of the PC.
fn reason(why: &'static str, linux_mb: u64) -> (String, Todo) {
    match why {
        "pc_memory_low" => (
            format!("too little free memory, its Linux has {linux_mb} MB"),
            Todo::Mend("free memory on the PC, or wait until an order there ends"),
        ),
        "pc_busy" => (
            "it has as many orders as it may have".to_owned(),
            Todo::Wait("wait until an order there ends"),
        ),
        "pc_not_ready" => (
            "a program or its way to the network is missing".to_owned(),
            Todo::Mend("look what the agents' side of the PC misses"),
        ),
        "pc_places_unread" => (
            "the places given on this server cannot be read".to_owned(),
            Todo::Mend("look at the list of given places on this server"),
        ),
        other => (other.to_owned(), Todo::Mend("look why the PC refuses work")),
    }
}
/// Something that is not as it should be.
enum Todo {
    Mend(&'static str),
    Wait(&'static str),
}

/// What became of an order.
enum Life {
    /// Its `ap run` lives.
    Lives,
    /// The store still calls it running, and its `ap run` is gone.
    Gone,
    /// It ended, in this state, at this time if that is known.
    Ended(String, Option<u64>),
    Unknown,
}
/// The store is not believed when it says `running`: the record and its `ap run` are looked at (`specs/ap/run.md` R25).
fn life(s: &impl System, f: &Value, now: u64) -> Life {
    let when = |v: &Value| v.as_str().and_then(run::parse_rfc3339);
    if f["status"] != "running" {
        let state = f["state"].as_str().unwrap_or(text(&f["status"]));
        return Life::Ended(state.to_owned(), when(&f["ended_at"]));
    }
    let started = when(&f["started_at"]).unwrap_or(now);
    let age = Duration::from_secs(now.saturating_sub(started));
    let bytes = f["record"].as_str().and_then(|p| s.read(p).ok());
    let rec = bytes.and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    match rec.filter(Value::is_object) {
        Some(rec) => match rec["state"].as_str() {
            Some(state) if state != "running" => Life::Ended(state.to_owned(), when(&rec["end"])),
            _ if run::gone(s, &rec, age) => Life::Gone,
            _ => Life::Lives,
        },
        None if age >= run::OLD_AGE => Life::Gone,
        None => Life::Unknown,
    }
}
/// A short word of the store, unless it is none or could be a login, an address or a machine name.
fn plain(t: &str, pc: &Pc) -> String {
    let low = t.to_lowercase();
    let logins = [Some(&pc.ssh), pc.stages.as_ref().map(|t| &t.ssh)];
    let named = logins.into_iter().flatten().any(|login| {
        let login = login.to_lowercase();
        let host = door::host_of(&login);
        let parts = [login.split('@').next(), host.split('.').next()];
        let mut parts = parts.into_iter().flatten().filter(|p| !p.is_empty());
        parts.any(|p| low.contains(p))
    });
    let word = |c: char| c.is_ascii_alphanumeric() || "._:-".contains(c);
    let part = |c: char| !(c.is_ascii_hexdigit() || ".:".contains(c));
    let address = |p: &str| p.trim_matches('.').parse::<IpAddr>().is_ok();
    let shown = !t.is_empty() && t.chars().all(word) && !named && !low.split(part).any(address);
    if shown { t } else { "(not shown)" }.to_owned()
}
fn order_line(key: &str, f: &Value, life: &Life, (pc, now): (&Pc, u64)) -> String {
    let started = run::parse_rfc3339(text(&f["started_at"]));
    let started = started.map_or("at an unknown time".to_owned(), |t| clock(t, now));
    let state = match life {
        Life::Lives => "running".to_owned(),
        Life::Gone => "lost (its ap run is gone)".to_owned(),
        Life::Ended(state, _) => plain(state, pc),
        Life::Unknown => "not known whether it runs (its record cannot be read)".to_owned(),
    };
    format!(
        "- {} {}, started {started}, {state}: {}",
        plain(text(&f["role"]), pc),
        plain(text(&f["model"]), pc),
        plain(key, pc)
    )
}
type Order = (String, Value, Life);
/// `<label>: <count>` and a line for each order, the oldest first.
fn listed(out: &mut Vec<String>, label: &str, orders: &[&Order], at: (&Pc, u64)) {
    if orders.is_empty() {
        return out.push(format!("{label}: none"));
    }
    out.push(format!("{label}: {}", orders.len()));
    let named = orders.iter().take(ORDERS);
    out.extend(named.map(|(key, f, life)| order_line(key, f, life, at)));
    if orders.len() > ORDERS {
        out.push(format!("- (+{} more)", orders.len() - ORDERS));
    }
}

/// How many patches of authors still lie on the PC, and how many of the files that say so cannot be read; None when the
/// directory cannot be read.
fn patches(s: &impl System, pc: &Pc) -> Option<(usize, usize)> {
    let entries = match std::fs::read_dir(door::owed_dir(s)) {
        Ok(d) => d,
        Err(e) if e.kind() == ErrorKind::NotFound => return Some((0, 0)),
        Err(_) => return None,
    };
    let (mut owed, mut unread) = (0, 0);
    for entry in entries {
        let path = entry.ok()?.path();
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            // Another call has just fetched that patch.
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => vec![],
        };
        let debt: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        match debt["ssh"].as_str() {
            Some(ssh) => {
                let stages = pc.stages.as_ref().is_some_and(|t| t.ssh == ssh);
                owed += usize::from(stages || ssh == pc.ssh);
            }
            None => unread += 1,
        }
    }
    Some((owed, unread))
}

fn lines(s: &mut impl System, store: Option<&str>, pc: &Pc) -> Vec<String> {
    let wall = s.wall();
    let now = wall
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let windows =
        (pc.windows.as_ref()).map(|_| check::read_windows_memory_status(&s.environment(), wall));
    let contact = contact(s);
    let known = contact.as_ref().ok();
    let watched =
        known.is_some_and(|c| c.asked <= now + AHEAD && now.saturating_sub(c.asked) <= WATCHED);
    // Since when the guard has no answer although it asks; the start is surely right only when it had one before.
    let silent = known.filter(|_| watched).and_then(|c| {
        let from = c.answered.max(c.since)?;
        Some((from, c.answered == Some(from)))
    });
    let heard = known.and_then(|c| c.answered);
    let recent = known
        .and_then(|c| c.gap.as_ref())
        .filter(|g| g.to <= now + AHEAD && now.saturating_sub(g.to) <= DAY);

    // The store before the doors, so that a PC that hangs takes no time from it.
    let end = s.now() + STORE;
    let active = vec![eq("status", "active")];
    let holds = store::pages_until(
        s,
        store,
        "hold",
        active,
        &["status", "subject", "set_at"],
        end,
    );
    let holds = holds.map(|mut h| {
        h.retain(|(_, f)| door::holds_pc(f));
        h
    });
    // Without the holds the store does not answer: it is not asked again.
    let runs = holds.as_ref().and_then(|_| {
        let select = [
            "role",
            "model",
            "status",
            "state",
            "started_at",
            "ended_at",
            "record",
            "host",
        ];
        let running = vec![eq("status", "running")];
        let mut runs: Vec<Found> = store::pages_until(s, store, "run", running, &select, end)?;
        // The earliest beginning an absence can have, whatever the doors will say.
        let begins = [silent.map(|(from, _)| from), heard, recent.map(|g| g.from)];
        if let Some(from) = begins.into_iter().flatten().min() {
            let begun = vec![json!({"ge": ["started_at", utc(from.saturating_sub(DAY))]})];
            runs.extend(store::pages_until(s, store, "run", begun, &select, end)?);
        }
        runs.retain(|(_, f)| f["host"]["object_type"] == "host" && f["host"]["native_key"] == "pc");
        Some(runs.into_iter().collect::<BTreeMap<_, _>>())
    });
    let orders = runs.map(|runs| {
        let judged = runs.into_iter().map(|(key, f)| {
            let life = life(s, &f, now);
            (key, f, life)
        });
        let mut judged: Vec<Order> = judged.collect();
        judged.sort_by_key(|(_, f, _)| text(&f["started_at"]).to_owned());
        judged
    });
    let patches = patches(s, pc);
    let Doors {
        doors,
        away,
        deaf_here,
    } = knock(s, pc, windows);

    let unheard = silent.filter(|(from, _)| !away && now.saturating_sub(*from) >= WATCHED);
    // The absence whose cost is told: the present one, else the last of a day.
    let gap = match (away, unheard) {
        (true, _) => silent
            .map(|(from, _)| from)
            .or(heard)
            .map(|from| (from, now)),
        (_, Some((from, _))) => Some((from, now)),
        _ => recent.map(|g| (g.from, g.to)),
    };
    let caught = |f: &Value, life: &Life| {
        let started = run::parse_rfc3339(text(&f["started_at"]));
        gap.zip(started).is_some_and(|((from, to), started)| {
            let over = match life {
                Life::Ended(_, end) => end.is_some_and(|end| end < from),
                // Nobody knows when it ended; no run lasts longer than that.
                Life::Gone => from.saturating_sub(started) > run::OLD_AGE.as_secs(),
                Life::Lives | Life::Unknown => false,
            };
            started < to && !over
        })
    };

    let mut out = vec![];
    let mut todo: Vec<Todo> = vec![];
    let mut now_line: Vec<String> = vec![];
    for (name, said) in &doors {
        now_line.push(match said {
            _ if deaf_here => format!("{name} NOT ASKED"),
            Door::Takes => format!("{name} answer"),
            Door::Silent => {
                if !away {
                    todo.push(Todo::Mend(match *name {
                        "tests" => "look why the PC answers no tests",
                        _ => "look why the PC answers no agents",
                    }));
                }
                format!("{name} NO ANSWER")
            }
            Door::Refuses(refused, linux_mb) => {
                let each = refused.iter().map(|(what, why)| {
                    let (words, mend) = reason(why, *linux_mb);
                    todo.push(mend);
                    format!("TAKE {what} ({words})")
                });
                let each: Vec<String> = each.collect();
                format!("{name} answer but {}", each.join(", "))
            }
        });
    }
    if deaf_here {
        now_line.push("the network of this server (tailscale) DOES NOT WORK".to_owned());
        todo.push(Todo::Mend(
            "look at tailscale on this server, not at the PC",
        ));
    } else if away {
        todo.push(Todo::Mend("look whether the PC is on and has network"));
    }
    match windows {
        Some(WindowsMemoryRead::Fresh(w)) => {
            now_line.push(format!("Windows memory {} MB free", w.free_mb));
        }
        Some(WindowsMemoryRead::Unknown(why)) => {
            now_line.push(format!("Windows memory NO READING ({why})"));
            if !away && !deaf_here {
                todo.push(Todo::Mend("look why Windows gives no reading"));
            }
        }
        None => {}
    }
    out.push(format!("now: {}", now_line.join(", ")));

    let battery = known.and_then(|c| c.battery.zip(c.mains).zip(c.answered));
    // The guard watches, and what it wrote down lacks a part.
    let part = watched && (battery.is_none() || known.is_some_and(|c| c.since.is_none()));
    let at = |t: u64| clock(t, now);
    out.push(format!(
        "away: {}",
        match (known, recent) {
            (None, _) if away => "now, since when is not known".to_owned(),
            (None, _) => "not known".to_owned(),
            (Some(_), _) if away => match (silent, heard) {
                (Some((from, true)), _) => format!("since {}", at(from)),
                (Some((from, false)), _) => format!("since {} or earlier", at(from)),
                (None, Some(t)) => format!("now, since when is not known (last heard {})", at(t)),
                (None, None) => "now, since when is not known".to_owned(),
            },
            _ if let Some((from, _)) = unheard => {
                format!(
                    "from {} until just now, or the battery guard gets no answer",
                    at(from)
                )
            }
            (Some(c), Some(g)) => {
                let again = match g.restarted {
                    Some(true) => "restarted",
                    Some(false) => "not restarted",
                    None => "not known whether it restarted",
                };
                let (from, to) = (at(g.from), at(g.to));
                let long = minutes(g.to.saturating_sub(g.from));
                let rest = match c.since {
                    _ if !watched => format!("; not known since {}", at(c.asked)),
                    Some(since) if since > g.to => {
                        format!("; not watched all the time until {}", at(since))
                    }
                    _ => String::new(),
                };
                format!("from {from} to {to} ({long}), {again}{rest}")
            }
            (Some(c), None) => match c.since {
                _ if !watched => format!("not known since {}", at(c.asked)),
                Some(since) if now.saturating_sub(since) >= DAY =>
                    "not in the last 24 hours".to_owned(),
                Some(since) => format!("not since {}; before that not known", at(since)),
                None => "not known".to_owned(),
            },
        }
    ));
    out.push(match battery {
        Some(((percent, mains), read)) => {
            if !mains && !away {
                todo.push(Todo::Mend("plug the charger in"));
            }
            let power = if mains { "charging" } else { "NOT charging" };
            format!("battery: {percent} %, {power}, read {}", at(read))
        }
        None => "battery: not known".to_owned(),
    });
    out.push(match &contact {
        Ok(c) if watched => format!("watched: yes, last asked {}", at(c.asked)),
        Ok(c) => format!("watched: NO, last asked {}", at(c.asked)),
        Err(why) => format!("watched: NO, {why}"),
    });
    if !watched {
        todo.push(Todo::Mend("look why the battery guard does not watch"));
    } else if unheard.is_some() || (part && !away) {
        todo.push(Todo::Mend(
            "ask again in a minute, then look why the battery guard gets no answer",
        ));
    }

    match &orders {
        None => {
            for label in [
                "orders there now",
                "orders caught by the gap",
                "other lost orders",
            ] {
                out.push(format!("{label}: {NO_STORE}"));
            }
            todo.push(Todo::Mend("ask again when the store answers"));
        }
        Some(orders) => {
            let of = |keep: &dyn Fn(&Value, &Life) -> bool| {
                let rows = orders.iter().filter(|(_, f, l)| keep(f, l));
                rows.collect::<Vec<&Order>>()
            };
            let there = of(&|_, l| matches!(l, Life::Lives | Life::Unknown));
            listed(&mut out, "orders there now", &there, (pc, now));
            if there.iter().any(|(_, _, l)| matches!(l, Life::Unknown)) {
                todo.push(Todo::Mend("look at the order whose record cannot be read"));
            }
            // Without the guard's word nobody knows of a gap that could have caught one.
            match gap.is_some() || (watched && known.is_some_and(|c| c.since.is_some())) {
                true => {
                    let rows = of(&caught);
                    listed(&mut out, "orders caught by the gap", &rows, (pc, now));
                    let bad = |l: &Life| match l {
                        Life::Lives | Life::Unknown => false,
                        Life::Ended(state, _) => state != "ok",
                        Life::Gone => true,
                    };
                    if rows.iter().any(|(_, _, l)| bad(l)) {
                        todo.push(Todo::Mend("read the caught orders"));
                    }
                }
                false => out.push(
                    "orders caught by the gap: not known (nobody wrote down when the PC was away)"
                        .to_owned(),
                ),
            }
            let lost = of(&|f, l| matches!(l, Life::Gone) && !caught(f, l));
            listed(&mut out, "other lost orders", &lost, (pc, now));
            if !lost.is_empty() {
                todo.push(Todo::Mend("read the other lost orders"));
            }
        }
    }
    let unread = "look at the list of patches that cannot be read";
    out.push(match patches {
        Some((0, 0)) => "patches still on the PC: none".to_owned(),
        Some((owed, 0)) => format!("patches still on the PC: {owed}"),
        Some((owed, files)) => {
            todo.push(Todo::Mend(unread));
            format!(
                "patches still on the PC: {owed}, and {files} not known (the file cannot be read)"
            )
        }
        None => {
            todo.push(Todo::Mend(unread));
            "patches still on the PC: not known (their list cannot be read)".to_owned()
        }
    });
    let held = holds.as_ref().is_some_and(|h| !h.is_empty());
    out.push(match &holds {
        None => format!("held: {NO_STORE}"),
        Some(h) if h.is_empty() => "held: no".to_owned(),
        Some(h) => {
            todo.push(Todo::Mend("see whether what the hold waits for has come"));
            let set = h
                .iter()
                .filter_map(|(_, f)| run::parse_rfc3339(text(&f["set_at"])));
            let since = set.min().map_or("an unknown time".to_owned(), at);
            let holds = if h.len() == 1 { "hold" } else { "holds" };
            let words = "its words: ap status --all";
            format!("held: yes, {} {holds} since {since} ({words})", h.len())
        }
    });
    out.push(format!("not asked: {NOT_ASKED}"));
    let mut said: Vec<&str> = vec![];
    for Todo::Mend(t) | Todo::Wait(t) in &todo {
        if !said.contains(t) {
            said.push(t);
        }
    }
    out.push(match said.is_empty() {
        true => "do: nothing".to_owned(),
        false => format!("do: {}", said.join("; ")),
    });
    // The first line follows from the last, so that `well` never stands over something to do.
    let word = match () {
        () if away => "away",
        () if held => "held",
        () if todo.iter().any(|t| matches!(t, Todo::Mend(_))) => "not well",
        () if !todo.is_empty() => "busy",
        () => "well",
    };
    out.insert(0, format!("pc: {word}"));
    out
}
