//! Whether a launch on the PC still lives (`specs/ap/run.md` R96): what its side said on the link, the
//! question about it that `check/ask.sh` answers there (R95), and the reading of the answers.
use super::pc;
use crate::check::{Stages, quote};
use crate::host::System;
use serde_json::Value;
use std::{
    fs::File,
    os::unix::fs::FileExt,
    time::{Duration, Instant},
};

/// The question, run as `bash -c` on the PC (R95).
const ASK: &str = include_str!("../check/ask.sh");
/// The stream's bytes that one answer brings at most, and its first line with room to spare.
const ANSWER_MAX: u64 = (1 << 20) + 96;
/// Nothing for this long: the first question. Then one every `AGAIN` while it stays quiet.
const QUIET: Duration = Duration::from_secs(60);
const AGAIN: Duration = Duration::from_secs(45);
/// `gone` counts when it is answered again this much later.
pub(super) const GONE_AGAIN: Duration = Duration::from_secs(30);
/// Silence: nothing but vain questions for this long.
const SILENT: Duration = Duration::from_secs(300);
/// The clock of a call stands still from the last sign of life to the start of the second run, at most so
/// long (R97).
const CREDIT_MAX: Duration = Duration::from_secs(900);
/// The bound of a question. How one without an answer ended says nothing: a refused login and a PC that is
/// away may both end it early. The ping after it tells them apart: it is answered, it fails at once where
/// `tailscale` is down here, or it waits its 10 seconds in vain.
const ASK_MS: u64 = 15_000;
const PING_VAIN: Duration = Duration::from_millis(9_500);

/// What a question brought.
pub(super) enum Heard {
    /// The launch ended by itself and left a stream of `size` bytes, its patch and its exit.
    Done { size: u64, bytes: Vec<u8> },
    /// Its side runs; the stream holds `size` bytes.
    Lives { size: u64, bytes: Vec<u8> },
    /// The PC answers, and neither holds.
    Gone,
    /// No answer, and then a ping that waited its whole time in vain.
    Vain,
    /// Anything else: a refused login, `tailscale` down here, a PC that answers the ping alone.
    Neither,
}
impl Heard {
    /// No valid answer.
    pub(super) fn none(&self) -> bool {
        matches!(self, Heard::Vain | Heard::Neither)
    }
}
/// The answer of `ask.sh`; none when it cannot be read.
fn answer(out: &[u8]) -> Option<Heard> {
    let at = out.iter().position(|b| *b == b'\n')?;
    let head = std::str::from_utf8(&out[..at]).ok()?;
    let bytes = out[at + 1..].to_vec();
    let words: Vec<&str> = head.split(' ').collect();
    match words[..] {
        ["gone"] => Some(Heard::Gone),
        ["lives", size] => Some(Heard::Lives {
            size: size.parse().ok()?,
            bytes,
        }),
        ["done", exit, size] => {
            exit.parse::<u8>().ok()?;
            Some(Heard::Done {
                size: size.parse().ok()?,
                bytes,
            })
        }
        _ => None,
    }
}
/// One question about the launch `nonce`, with the stream from `from` when given (R96).
pub(super) fn ask(s: &mut impl System, stages: &Stages, nonce: &str, from: Option<u64>) -> Heard {
    let text = format!(
        "bash -c {} ap-stage-ask {} {} {}",
        quote(ASK),
        quote(&stages.work),
        quote(nonce),
        from.map_or("-".to_owned(), |n| n.to_string())
    );
    let (program, args) = pc::through_env(s, &["ssh", &stages.ssh, &text]);
    let reply = s.call_limit(&program, &args, &Value::Null, ASK_MS, ANSWER_MAX);
    if let Ok(reply) = reply
        && reply.success
        && let Some(heard) = answer(&reply.stdout)
    {
        return heard;
    }
    let began = s.now();
    if pc::pings(s, &stages.ssh) || s.now().duration_since(began) < PING_VAIN {
        return Heard::Neither;
    }
    Heard::Vain
}

/// What the PC's side says of one launch on its standard error, read as it grows.
#[derive(Default)]
struct Said {
    offset: u64,
    partial: Vec<u8>,
    skip: bool,
    locked: bool,
    ended: Option<u64>,
}
impl Said {
    /// Reads the new bytes of `errs` (without moving the file offset) for the lines `locked` (R58) and
    /// `ended` (R95) of the launch; whether there were any. An overlong line is skipped, so a noisy
    /// standard error cannot grow the buffer.
    fn read(&mut self, errs: &File, nonce: &str) -> bool {
        const MAX_LINE: usize = 4096;
        let before = self.offset;
        let mut buf = [0u8; 4096];
        while let Ok(n) = errs.read_at(&mut buf, self.offset) {
            if n == 0 {
                break;
            }
            self.offset += n as u64;
            for &b in &buf[..n] {
                if b == b'\n' {
                    if !self.skip {
                        self.line(nonce);
                    }
                    self.partial.clear();
                    self.skip = false;
                } else if !self.skip {
                    if self.partial.len() < MAX_LINE {
                        self.partial.push(b);
                    } else {
                        self.partial.clear();
                        self.skip = true;
                    }
                }
            }
        }
        self.offset > before
    }
    fn line(&mut self, nonce: &str) {
        let line = String::from_utf8_lossy(&self.partial);
        let Some(said) = line.trim_end_matches('\r').strip_prefix("stage: pc: ") else {
            return;
        };
        let words: Vec<&str> = said.split(' ').collect();
        match words[..] {
            ["locked", n] if n == nonce => self.locked = true,
            ["ended", n, _, size] if n == nonce => self.ended = size.parse().ok(),
            _ => {}
        }
    }
}

/// What the clock of the call is set back by when the second run starts at `now` (R97).
pub(super) fn credit(life: Instant, now: Instant) -> Duration {
    now.saturating_duration_since(life).min(CREDIT_MAX)
}
/// The one place of a moved author on this host (R97), an exclusive lock held until this is dropped and
/// released by the kernel when `ap run` dies.
pub(super) struct Turn(File);
impl Drop for Turn {
    fn drop(&mut self) {
        // Explicit, so that a child another thread forked just now cannot keep it.
        let _ = self.0.unlock();
    }
}
impl Turn {
    /// The place when it is free; none while another moved author has it.
    pub(super) fn take(s: &impl System) -> Option<Turn> {
        use std::os::unix::fs::OpenOptionsExt;
        let path = pc::moved_lock_path(s);
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path);
        match file {
            Ok(f) => f.try_lock().ok().map(|()| Turn(f)),
            Err(e) => {
                eprintln!(
                    "ap run: {}: {e}; no order moves to this host",
                    path.display()
                );
                None
            }
        }
    }
}
/// What waiting for a run on this host ended in, when the PC does not take the order back.
pub(super) enum Waited {
    Turn(Turn),
    /// The PC answers again.
    Back,
    /// Too little of the call's time is left.
    Late,
}
/// Waits for the place of a moved author; with `silence` only once the PC has been silent for 5 minutes
/// and once more with the place in hand (R97). `may` says whether a second run could still start.
pub(super) fn wait_turn(
    s: &mut impl System,
    stages: &Stages,
    nonce: &str,
    silence: bool,
    may: impl Fn(Instant) -> bool,
) -> Waited {
    let mut watch = Watch::new(stages, nonce, s.now());
    watch.link_over();
    loop {
        let now = s.now();
        if !may(now) {
            return Waited::Late;
        }
        if !silence {
            if let Some(turn) = Turn::take(s) {
                return Waited::Turn(turn);
            }
        } else if watch.due(now) {
            if !watch.ask(s, None).none() {
                return Waited::Back;
            }
            if watch.silent(s.now())
                && let Some(turn) = Turn::take(s)
            {
                match watch.ask(s, None) {
                    Heard::Vain => return Waited::Turn(turn),
                    Heard::Neither => {}
                    _ => return Waited::Back,
                }
            }
        }
        s.pause(Duration::from_millis(100));
    }
}

/// One launch on the PC, watched (R96).
pub(super) struct Watch<'a> {
    stages: &'a Stages,
    nonce: &'a str,
    said: Said,
    /// The last byte that came by the link, and the last valid answer.
    byte: Instant,
    answer: Instant,
    /// The last sign that the launch itself lived: a byte, `lives` or `done`.
    life: Instant,
    /// The last question that was neither answered nor in vain.
    neither: Option<Instant>,
    /// The start of the last question; none asks at once.
    asked: Option<Instant>,
    /// Whether the last question brought no valid answer, and whether it was in vain.
    unanswered: bool,
    vain: bool,
    /// The link ended without the line `ended`, or was ended here: the answers bring the stream.
    pub(super) cut: bool,
    told_neither: bool,
    told_silent: bool,
}
impl<'a> Watch<'a> {
    pub(super) fn new(stages: &'a Stages, nonce: &'a str, now: Instant) -> Self {
        Watch {
            stages,
            nonce,
            said: Said::default(),
            byte: now,
            answer: now,
            life: now,
            neither: None,
            asked: None,
            unanswered: false,
            vain: false,
            cut: false,
            told_neither: false,
            told_silent: false,
        }
    }
    /// Reads what the side said; whether it holds the key's lock.
    pub(super) fn read(&mut self, errs: &File, now: Instant) -> bool {
        if self.said.read(errs, self.nonce) {
            self.byte(now);
        }
        self.said.locked
    }
    /// A byte came by the link.
    pub(super) fn byte(&mut self, now: Instant) {
        self.byte = now;
        self.life = now;
        self.told_silent = false;
        self.vain = false;
    }
    /// Whether the side said that it ended, and the `held` bytes of the stream are all it kept.
    pub(super) fn ended(&self, held: u64) -> bool {
        self.said.ended.is_some_and(|size| held >= size)
    }
    /// The link is over: the next question comes at once.
    pub(super) fn link_over(&mut self) {
        self.cut = true;
        self.asked = None;
    }
    /// The last answer did not bring the whole stream: the next question comes at once.
    pub(super) fn more(&mut self) {
        self.asked = None;
    }
    pub(super) fn due(&self, now: Instant) -> bool {
        (self.cut || now.saturating_duration_since(self.byte) >= QUIET)
            && self
                .asked
                .is_none_or(|at| now.saturating_duration_since(at) >= AGAIN)
    }
    /// One question; what it brought is noted. `from` is where the stream held here ends, once the link
    /// no longer brings it.
    pub(super) fn ask(&mut self, s: &mut impl System, from: Option<u64>) -> Heard {
        self.asked = Some(s.now());
        let heard = ask(s, self.stages, self.nonce, from);
        let now = s.now();
        self.vain = matches!(heard, Heard::Vain);
        self.unanswered = heard.none();
        if matches!(heard, Heard::Lives { .. } | Heard::Done { .. }) {
            self.life = now;
        }
        match heard {
            Heard::Neither => self.neither = Some(now),
            Heard::Vain => {}
            _ => {
                self.answer = now;
                self.told_silent = false;
            }
        }
        heard
    }
    pub(super) fn life(&self) -> Instant {
        self.life
    }
    /// The PC is silent: the last question was in vain, and for 5 minutes nothing else was heard.
    pub(super) fn silent(&self, now: Instant) -> bool {
        let sign = self.byte.max(self.answer);
        let since = self.neither.map_or(sign, |n| n.max(sign));
        self.vain && now.saturating_duration_since(since) >= SILENT
    }
    /// A link that is over, and a last question without a valid answer.
    pub(super) fn unheard(&self) -> bool {
        self.cut && self.unanswered
    }
    /// True once: the first time that the PC neither answers nor is silent.
    pub(super) fn tell_neither(&mut self) -> bool {
        self.unanswered && !self.vain && !std::mem::replace(&mut self.told_neither, true)
    }
    /// True once in each silence.
    pub(super) fn tell_silent(&mut self) -> bool {
        !std::mem::replace(&mut self.told_silent, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    // spec: specs/ap/run.md#R96
    #[test]
    fn the_side_is_heard_by_whole_lines_of_its_own_launch_alone() {
        let path = std::env::temp_dir().join(format!("ap-said.{}", std::process::id()));
        let mut w = File::create(&path).unwrap();
        let r = File::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let mut said = Said::default();
        write!(w, "stage: pc: locked other\nstage: pc: lock").unwrap();
        assert!(said.read(&r, "n1") && !said.locked);
        assert!(!said.read(&r, "n1"), "nothing new");
        write!(w, "ed n1\r\n{}\n", "x".repeat(9000)).unwrap();
        assert!(said.read(&r, "n1") && said.locked && said.ended.is_none());
        write!(w, "xstage: pc: ended n1 0 5\nstage: pc: ended n1 0 -\n").unwrap();
        assert!(said.read(&r, "n1") && said.ended.is_none());
        writeln!(w, "stage: pc: ended n1 0 5").unwrap();
        assert!(said.read(&r, "n1") && said.ended == Some(5));
    }

    // spec: specs/ap/run.md#R96
    #[test]
    fn an_answer_that_cannot_be_read_is_none() {
        assert!(matches!(answer(b"gone\n"), Some(Heard::Gone)));
        assert!(
            matches!(answer(b"lives 7\nab"), Some(Heard::Lives { size: 7, bytes }) if bytes == b"ab")
        );
        assert!(
            matches!(answer(b"done 124 2\n"), Some(Heard::Done { size: 2, bytes }) if bytes.is_empty())
        );
        for bad in [
            "",
            "gone",
            "lives\n",
            "lives x\n",
            "done 0\n",
            "done 999 1\n",
            "motd\ngone\n",
        ] {
            assert!(answer(bad.as_bytes()).is_none(), "{bad:?}");
        }
    }
}
