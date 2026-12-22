//! Thin binary over the `ont` library. Standard input is read by `run`, and
//! only for the commands that take a request; when it is a terminal such a
//! command is refused at once instead of waiting on it.
use std::io::{IsTerminal, Write};

fn uids() -> (u32, u32) {
    // /proc/self/status: "Uid: real, effective, saved, fs".
    let Ok(text) = std::fs::read_to_string("/proc/self/status") else {
        return (u32::MAX, u32::MAX);
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let fields: Vec<u32> = rest
                .split_whitespace()
                .filter_map(|f| f.parse().ok())
                .collect();
            if fields.len() >= 2 {
                return (fields[0], fields[1]);
            }
        }
    }
    (u32::MAX, u32::MAX)
}

struct RawStdin<'a>(&'a std::io::Stdin);

impl std::io::Read for RawStdin<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        rustix::io::read(self.0, buf).map_err(std::io::Error::from)
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (real, effective) = uids();
    let stdin = std::io::stdin();
    let terminal = stdin.is_terminal();
    let ready = || {
        if terminal {
            return false;
        }
        let mut fds = [rustix::event::PollFd::new(
            &stdin,
            rustix::event::PollFlags::IN,
        )];
        let zero = rustix::event::Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        loop {
            match rustix::event::poll(&mut fds, Some(&zero)) {
                Ok(n) => {
                    return n > 0 && fds[0].revents().contains(rustix::event::PollFlags::IN);
                }
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => return false,
            }
        }
    };
    let outcome =
        ont::cli::run_from_ready(&args, RawStdin(&stdin), terminal, ready, real, effective);
    if !outcome.stdout.is_empty() {
        let _ = write!(std::io::stdout().lock(), "{}", outcome.stdout);
    }
    if !outcome.stderr.is_empty() {
        let _ = write!(std::io::stderr().lock(), "{}", outcome.stderr);
    }
    std::process::exit(outcome.code);
}
