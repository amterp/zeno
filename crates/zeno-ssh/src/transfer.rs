//! Copying files over a [`Remote`]'s master with `sftp`, which streams them rather than holding
//! them in memory and needs nothing installed on the far machine beyond its sshd.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use crate::Remote;

/// Stops an `sftp` run that is still going.
pub type Stop = Box<dyn FnOnce() + Send>;

/// One path as a single `sftp` batch word: quoted, with its quotes and backslashes escaped, so a
/// name holding spaces, globs or quotes is taken literally.
pub fn sftp_word(path: &str) -> String {
    let mut word = String::from("\"");
    for ch in path.chars() {
        if matches!(ch, '\\' | '"') {
            word.push('\\');
        }
        word.push(ch);
    }
    word.push('"');
    word
}

/// Runs `batch` through `sftp` over the master, failing on its first failing command.
pub fn sftp(connection: &Remote, batch: &str) -> Result<(), String> {
    sftp_stoppable(connection, batch, |_| {})
}

/// The same, handing `stoppable` a [`Stop`] that ends the run early, as when a person cancels an
/// upload they started. A stopped run fails.
pub fn sftp_stoppable(
    connection: &Remote,
    batch: &str,
    stoppable: impl FnOnce(Stop),
) -> Result<(), String> {
    run_stoppable(connection.sftp_batch(), batch, stoppable)
        .map_err(|error| format!("sftp {error}"))
}

/// Runs `command` with `input` on its stdin. The child is reaped and signalled only under one lock,
/// so a stop that arrives as it exits cannot signal another process given its pid.
fn run_stoppable(
    mut command: Command,
    input: &str,
    stoppable: impl FnOnce(Stop),
) -> Result<(), String> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not start: {error}"))?;
    let stdin = child.stdin.take().ok_or("has no input")?;
    let mut stderr = child.stderr.take().ok_or("has no error output")?;
    let errors = thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let child = Arc::new(Mutex::new(child));
    let stopping = Arc::clone(&child);
    stoppable(Box::new(move || {
        let mut child = stopping.lock().unwrap_or_else(PoisonError::into_inner);
        // Reaping happens under this lock too, so an unreaped child's pid is still its own.
        // SIGTERM rather than Child::kill's SIGKILL: sftp ends its ssh transport on SIGTERM, and
        // a transport left running holds the error pipe open.
        if matches!(child.try_wait(), Ok(None))
            && let Ok(pid) = libc::pid_t::try_from(child.id())
        {
            // SAFETY: kill takes a pid and a signal and touches no memory of ours.
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
    }));
    let written = { stdin }.write_all(input.as_bytes());
    let status = loop {
        let reaped = child.lock().unwrap_or_else(PoisonError::into_inner).try_wait();
        match reaped {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(POLL),
            Err(error) => return Err(format!("did not finish: {error}")),
        }
    };
    let errors = errors.join().unwrap_or_default();
    if !status.success() {
        return Err(format!("failed: {}", errors.trim()));
    }
    written.map_err(|error| format!("could not send the command: {error}"))
}

const POLL: Duration = Duration::from_millis(20);

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{Stop, run_stoppable, sftp_word};

    fn sh(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn a_run_reads_its_input_and_reports_its_errors() {
        assert_eq!(run_stoppable(sh("read line; [ \"$line\" = put ]"), "put\n", |_| {}), Ok(()));
        let failed = run_stoppable(sh("echo refused >&2; exit 3"), "", |_| {}).unwrap_err();
        assert_eq!(failed, "failed: refused");
    }

    #[test]
    fn a_stop_ends_a_run_that_is_still_going() {
        let started = Instant::now();
        let stopped = run_stoppable(sh("exec sleep 30"), "", |stop| {
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(100));
                stop();
            });
        });
        assert!(stopped.is_err());
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_stop_lets_the_run_end_what_it_started() {
        let started = Instant::now();
        let stopped =
            run_stoppable(sh("sleep 30 & trap 'kill $!; exit 1' TERM; wait"), "", |stop| {
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(200));
                    stop();
                });
            });
        assert!(stopped.is_err());
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[test]
    fn a_stop_racing_the_runs_own_exit_or_after_it_does_nothing() {
        for _ in 0..20 {
            let held: Arc<Mutex<Option<Stop>>> = Arc::default();
            let racing = Arc::clone(&held);
            let run = thread::spawn(move || {
                run_stoppable(sh("exit 0"), "", |stop| *racing.lock().unwrap() = Some(stop))
            });
            loop {
                if let Some(stop) = held.lock().unwrap().take() {
                    stop();
                    break;
                }
                thread::yield_now();
            }
            let _ = run.join().unwrap();
        }
        let kept: Arc<Mutex<Option<Stop>>> = Arc::default();
        let keeping = Arc::clone(&kept);
        assert_eq!(
            run_stoppable(sh("true"), "", |stop| *keeping.lock().unwrap() = Some(stop)),
            Ok(())
        );
        kept.lock().unwrap().take().unwrap()();
    }

    #[test]
    fn sftp_receives_one_quoted_literal() {
        assert_eq!(sftp_word("/tmp/[draft] \"a'\\b\".txt"), r#""/tmp/[draft] \"a'\\b\".txt""#);
    }
}
