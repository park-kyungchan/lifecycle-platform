//! `ap status pc`: is the PC well, now (`specs/ap/status.md` R71)? It asks the PC's two doors itself, reads what the
//! battery guard wrote down, the reading of Windows' memory and the store, and prints plain lines, the worst first.
//! What could not be read is said, and is never taken for well. It writes nothing and names no login or address.
use super::{DAY, active_holds, one, text, utc};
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
    time::{Duration, UNIX_EPOCH},
};

/// Where the battery guard keeps its files, unless `AP_BATTERY_STATE_DIR` names another directory.
const GUARD: &str = "/var/lib/agent-platform/battery-guard";
/// The guard asks every minute: after so many seconds without a question nobody watches, and after so many without an
/// answer the PC is away (`CONTACT_GAP_SECONDS` of `scripts/ap-battery-guard`).
const WATCHED: u64 = 300;
/// What the clocks of two writers on this host may differ.
const AHEAD: u64 = 60;
const DOOR_MS: u64 = 15_000;
/// The orders a list names; the others are counted.
const ORDERS: usize = 10;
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

/// How the PC's side stands, as far as this server can tell.
struct Doors {
    /// Each door's name and whether it answered.
    doors: Vec<(&'static str, bool)>,
    /// No name answered although this server's own network works.
    away: bool,
    /// `tailscale` of this server does not work, so nothing was learned of the PC.
    deaf_here: bool,
}
/// Asks each door: a ping of its name, then one word over `tailscale ssh`. A name that does not answer is asked no
/// further.
fn knock(s: &mut impl System, pc: &Pc) -> Doors {
    let mut names = vec![("tests", pc.ssh.as_str())];
    names.extend(pc.stages.as_ref().map(|t| ("agents", t.ssh.as_str())));
    let (mut doors, mut heard) = (vec![], false);
    for (name, ssh) in names {
        let pinged = door::pings(s, ssh);
        heard |= pinged;
        let said = pinged
            .then(|| door::call(s, &["ssh", ssh, "echo ap-ok"], DOOR_MS))
            .flatten();
        doors.push((name, said.is_some_and(|b| b.trim_ascii() == b"ap-ok")));
    }
    // A failed ping alone does not tell a PC that is off from a network that is down here.
    let deaf_here = !heard && door::call(s, &["status", "--peers=false"], 5_000).is_none();
    Doors {
        doors,
        away: !heard && !deaf_here,
        deaf_here,
    }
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
fn order_line(f: &Value, life: &Life, now: u64) -> String {
    let started = run::parse_rfc3339(text(&f["started_at"]));
    let started = started.map_or("at an unknown time".to_owned(), |t| clock(t, now));
    let state = match life {
        Life::Lives => "running",
        Life::Gone => "lost (its ap run is gone)",
        Life::Ended(state, _) => state,
        Life::Unknown => "not known whether it runs (its record cannot be read)",
    };
    one(&format!(
        "- {} {}, started {started}, {state}: {}",
        text(&f["role"]),
        text(&f["model"]),
        f["record"].as_str().unwrap_or("no record")
    ))
}
/// `<label>: <count>` and a line for each order, the oldest first.
fn listed(out: &mut Vec<String>, label: &str, orders: &[(&Value, &Life)], now: u64) {
    if orders.is_empty() {
        return out.push(format!("{label}: none"));
    }
    out.push(format!("{label}: {}", orders.len()));
    let named = orders.iter().take(ORDERS);
    out.extend(named.map(|(f, life)| order_line(f, life, now)));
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

/// A text of the store without the PC's logins and names.
fn unnamed(t: &str, pc: &Pc) -> String {
    let logins = [Some(&pc.ssh), pc.stages.as_ref().map(|t| &t.ssh)];
    let logins: Vec<&String> = logins.into_iter().flatten().collect();
    let names = logins.iter().map(|l| door::host_of(l));
    let all = logins.iter().map(|l| l.as_str()).chain(names);
    one(&all.fold(t.to_owned(), |t, name| t.replace(name, "the PC")))
}

fn lines(s: &mut impl System, store: Option<&str>, pc: &Pc) -> Vec<String> {
    let Doors {
        doors,
        away,
        deaf_here,
    } = knock(s, pc);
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
    let unheard = silent.filter(|(from, _)| !away && now.saturating_sub(*from) >= WATCHED);
    let recent = known
        .and_then(|c| c.gap.as_ref())
        .filter(|g| g.to <= now + AHEAD && now.saturating_sub(g.to) <= DAY);
    // The absence whose cost is told: the present one, else the last of a day.
    let heard = known.and_then(|c| c.answered);
    let gap = match (away, unheard) {
        (true, _) => silent
            .map(|(from, _)| from)
            .or(heard)
            .map(|from| (from, now)),
        (_, Some((from, _))) => Some((from, now)),
        _ => recent.map(|g| (g.from, g.to)),
    };

    let on_pc = |f: &Value, member: &str| {
        f[member]["object_type"] == "host" && f[member]["native_key"] == "pc"
    };
    let holds = active_holds(s, store).ok().map(|mut h| {
        h.retain(|(_, f)| on_pc(f, "subject"));
        h
    });
    // Without the holds the store does not answer: it is not asked again.
    let runs = holds.as_ref().and_then(|_| {
        let running = vec![json!({"eq": ["status", "running"]})];
        let mut runs: Vec<Found> = store::search_bulk(s, store, "run", running).ok()?;
        if let Some((from, _)) = gap {
            let since = utc(from.saturating_sub(DAY));
            let begun = vec![json!({"ge": ["started_at", since]})];
            runs.extend(store::search_bulk(s, store, "run", begun).ok()?);
        }
        runs.retain(|(_, f)| on_pc(f, "host"));
        Some(runs.into_iter().collect::<BTreeMap<_, _>>())
    });
    let orders = runs.map(|runs| {
        let judged = runs.into_values().map(|f| {
            let life = life(s, &f, now);
            (f, life)
        });
        let mut judged: Vec<(Value, Life)> = judged.collect();
        judged.sort_by_key(|(f, _)| text(&f["started_at"]).to_owned());
        judged
    });
    let there = |life: &Life| matches!(life, Life::Lives | Life::Unknown);
    let caught = |f: &Value, life: &Life| {
        let started = run::parse_rfc3339(text(&f["started_at"]));
        gap.zip(started).is_some_and(|((from, to), started)| {
            let over = matches!(life, Life::Ended(_, Some(end)) if *end < from);
            started < to && !over
        })
    };
    let patches = patches(s, pc);

    let windows_silent = matches!(windows, Some(WindowsMemoryRead::Unknown(_)));
    let unread_order = (orders.iter().flatten()).any(|(_, l)| matches!(l, Life::Unknown));
    let unread_patch = patches.is_none_or(|(_, unread)| unread > 0);
    let battery = known.and_then(|c| c.battery.zip(c.mains).zip(c.answered));
    // The guard watches, and what it wrote down lacks a part.
    let part = watched && (battery.is_none() || known.is_some_and(|c| c.since.is_none()));
    let amiss = deaf_here
        || doors.iter().any(|(_, answers)| !answers)
        || windows_silent
        || !watched
        || part
        || unheard.is_some()
        || orders.is_none()
        || unread_order
        || unread_patch;
    let word = match () {
        () if away => "away",
        () if holds.as_ref().is_some_and(|h| !h.is_empty()) => "held",
        () if amiss => "not well",
        () => "well",
    };
    let mut out = vec![format!("pc: {word}")];
    let mut todo: Vec<&str> = vec![];

    let mut now_line: Vec<String> = doors
        .iter()
        .map(|(name, answers)| match (deaf_here, answers) {
            (true, _) => format!("{name} NOT ASKED"),
            (_, true) => format!("{name} answer"),
            (_, false) => format!("{name} NO ANSWER"),
        })
        .collect();
    if deaf_here {
        now_line.push("the network of this server (tailscale) DOES NOT WORK".to_owned());
        todo.push("look at tailscale on this server, not at the PC");
    } else if away {
        todo.push("look whether the PC is on and has network");
    } else {
        for (name, _) in doors.iter().filter(|(_, answers)| !answers) {
            todo.push(match *name {
                "tests" => "look why the PC takes no tests",
                _ => "look why the PC takes no agents",
            });
        }
    }
    match windows {
        Some(WindowsMemoryRead::Fresh(w)) => {
            now_line.push(format!("Windows memory {} MB free", w.free_mb));
        }
        Some(WindowsMemoryRead::Unknown(why)) => {
            now_line.push(format!("Windows memory NO READING ({why})"));
            if !away && !deaf_here {
                todo.push("look why Windows gives no reading");
            }
        }
        None => {}
    }
    out.push(format!("now: {}", now_line.join(", ")));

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
                todo.push("plug the charger in");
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
        todo.push("look why the battery guard does not watch");
    } else if unheard.is_some() || (part && !away) {
        todo.push("ask again in a minute, then look why the battery guard gets no answer");
    }

    match &orders {
        None => {
            out.push(format!("orders there now: {NO_STORE}"));
            out.push(format!("orders caught by the gap: {NO_STORE}"));
            todo.push("ask again when the store answers");
        }
        Some(orders) => {
            let of = |keep: &dyn Fn(&Value, &Life) -> bool| {
                let rows = orders.iter().filter(|(f, l)| keep(f, l));
                rows.map(|(f, l)| (f, l)).collect::<Vec<_>>()
            };
            listed(&mut out, "orders there now", &of(&|_, l| there(l)), now);
            // Without the guard's word nobody knows of a gap that could have caught one.
            match gap.is_some() || (watched && known.is_some_and(|c| c.since.is_some())) {
                true => {
                    let rows = of(&caught);
                    listed(&mut out, "orders caught by the gap", &rows, now);
                    let fine = |l: &Life| match l {
                        Life::Lives => true,
                        Life::Ended(state, _) => state == "ok",
                        Life::Gone | Life::Unknown => false,
                    };
                    if rows.iter().any(|(_, l)| !fine(l)) {
                        todo.push("read the caught orders");
                    }
                }
                false => out.push(
                    "orders caught by the gap: not known (nobody wrote down when the PC was away)"
                        .to_owned(),
                ),
            }
        }
    }
    out.push(match patches {
        Some((0, 0)) => "patches still on the PC: none".to_owned(),
        Some((owed, 0)) => format!("patches still on the PC: {owed}"),
        Some((owed, unread)) => {
            format!(
                "patches still on the PC: {owed}, and {unread} not known (the file cannot be read)"
            )
        }
        None => "patches still on the PC: not known (their list cannot be read)".to_owned(),
    });
    if unread_patch {
        todo.push("look at the list of patches that cannot be read");
    }
    out.push(match &holds {
        None => format!("held: {NO_STORE}"),
        Some(h) if h.is_empty() => "held: no".to_owned(),
        Some(h) => {
            todo.push("see whether what the hold waits for has come");
            let said = |f: &Value| {
                let (effect, until) = (text(&f["effect"]), text(&f["until"]));
                unnamed(&format!("{effect} (until: {until})"), pc)
            };
            let all: Vec<String> = h.iter().map(|(_, f)| said(f)).collect();
            format!("held: {}", all.join("; "))
        }
    });
    out.push(match todo.is_empty() {
        true => "do: nothing".to_owned(),
        false => format!("do: {}", todo.join("; ")),
    });
    out
}
