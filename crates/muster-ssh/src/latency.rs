//! How long a byte takes to reach the far machine and come back.

use std::io::{BufRead, BufReader, Write};
use std::process::{ChildStdin, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use crate::remote::Remote;

/// What a few round trips in a row took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoundTrips {
    pub median: Duration,
    pub worst: Duration,
    pub count: usize,
}

impl RoundTrips {
    /// How many to take: enough that one stall shows as the worst and leaves the median alone.
    pub const TAKEN: usize = 5;

    /// Nothing when there were none.
    pub fn of(mut took: Vec<Duration>) -> Option<RoundTrips> {
        took.sort_unstable();
        Some(RoundTrips {
            median: *took.get(took.len() / 2)?,
            worst: *took.last()?,
            count: took.len(),
        })
    }
}

/// Round trips over one ssh master, to the far machine and to the daemon on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkTimes {
    pub ssh: Result<RoundTrips, String>,
    /// The ssh connection's share included.
    pub daemon: Result<RoundTrips, String>,
}

impl LinkTimes {
    /// Times ssh over the master at `control_path`, for `within` at most, and then the daemon with
    /// `daemon`: one after the other, so that neither waits on the other's traffic.
    pub fn measure(
        control_path: &str,
        within: Duration,
        daemon: impl FnOnce() -> Result<Vec<Duration>, String>,
    ) -> LinkTimes {
        let ssh = Remote::at_master(control_path.to_string()).round_trips(within);
        let daemon = daemon().and_then(|took| {
            RoundTrips::of(took).ok_or_else(|| "the daemon was not asked".to_string())
        });
        LinkTimes { ssh, daemon }
    }

    /// What the daemon adds to ssh's round trip, when both are known.
    pub fn daemon_adds(&self) -> Option<Duration> {
        let (ssh, daemon) = (self.ssh.as_ref().ok()?, self.daemon.as_ref().ok()?);
        Some(daemon.median.saturating_sub(ssh.median))
    }
}

impl Remote {
    /// Times lines echoed by a `cat` over there, so nothing but ssh and that machine's scheduler
    /// is in the figure. A round trip still out at the end of `within` counts as what it had taken.
    pub fn round_trips(&self, within: Duration) -> Result<RoundTrips, String> {
        let deadline = Instant::now() + within;
        let mut ssh = self
            .command()
            .arg("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("could not run ssh ({error})"))?;
        let timed = match (ssh.stdin.take(), ssh.stdout.take()) {
            (Some(stdin), Some(stdout)) => {
                crate::remote::silence_sigpipe(&stdin);
                let (heard, lines) = mpsc::channel();
                std::thread::spawn(move || {
                    let mut lines = BufReader::new(stdout).split(b'\n').map_while(Result::ok);
                    while lines.next().is_some_and(|line| heard.send(line).is_ok()) {}
                });
                echoed(stdin, &lines, deadline)
            }
            _ => Err("ssh gave no pipes".to_string()),
        };
        let _ = ssh.kill();
        let _ = ssh.wait();
        timed
    }
}

fn echoed(
    mut to: ChildStdin,
    lines: &Receiver<Vec<u8>>,
    deadline: Instant,
) -> Result<RoundTrips, String> {
    let mut echo = |line: String| {
        let sent = Instant::now();
        let _ = writeln!(to, "{line}");
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match lines.recv_timeout(left) {
                // A login script can print, and leave its last line open.
                Ok(heard) if heard.ends_with(line.as_bytes()) => return Ok(sent.elapsed()),
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => return Err(Some(sent.elapsed())),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(None),
            }
        }
    };
    // Not counted: it also waits for the session to open and the shell to start.
    match echo("muster-echo-start".to_string()) {
        Ok(_) => {}
        Err(Some(_)) => return Err("nothing came back over ssh in time".to_string()),
        Err(None) => return Err("ssh ended without echoing anything".to_string()),
    }
    let mut took = Vec::new();
    for number in 0..RoundTrips::TAKEN {
        match echo(format!("muster-echo-{number}")) {
            Ok(elapsed) => took.push(elapsed),
            Err(Some(elapsed)) => {
                took.push(elapsed);
                break;
            }
            Err(None) => break,
        }
    }
    RoundTrips::of(took).ok_or_else(|| "ssh ended while it was being timed".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn times(ssh_ms: u64, daemon_ms: u64) -> LinkTimes {
        let trips = |ms| {
            RoundTrips::of(vec![Duration::from_millis(ms)]).ok_or_else(|| "none taken".to_string())
        };
        LinkTimes { ssh: trips(ssh_ms), daemon: trips(daemon_ms) }
    }

    #[test]
    fn the_daemons_share_is_what_ssh_does_not_account_for() {
        assert_eq!(times(20, 150).daemon_adds(), Some(Duration::from_millis(130)));
        assert_eq!(times(30, 25).daemon_adds(), Some(Duration::ZERO), "timed apart, so it can be");
        let unanswered = LinkTimes { daemon: Err("silent".into()), ..times(20, 20) };
        assert_eq!(unanswered.daemon_adds(), None);
    }
}
