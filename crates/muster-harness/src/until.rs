//! Waiting for something to become true, rather than sleeping and hoping.
//!
//! Every daemon-backed test needs this, and before it lived here each of them wrote its own:
//! twenty-four copies across four crates, with deadlines of two, ten, fifteen, twenty and
//! thirty seconds and poll intervals from one millisecond to fifty, and not one of the outliers
//! carrying a reason. `docs/testing.md` names that as the hazard - "a wait sized by guesswork
//! is the flake this rule exists to prevent" - and a copy per file is how the guesswork
//! spreads, because the way a test gets written is by copying the nearest one.
//!
//! In the neutral harness rather than beside a daemon, because it was written while tests ran
//! against herdr and muster-daemon both, and one copy was the point.

use std::cell::RefCell;
use std::fmt::Display;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// How long a wait may take before it counts as never happening.
///
/// One number for the whole suite, on every machine and at every load. It decides only how long
/// a broken test takes to say so, since a wait ends as soon as its condition holds. So it is
/// sized for the slowest machine the suite runs on: CI's macOS runner has 3 cores, starts the
/// suite at a load of 12 to 25 and takes 3.6 times as long over it as a 10-core Mac. This used
/// to be 20 seconds, and nearly every flake while 0.31.0 was built was a wait reaching it.
///
/// A test whose subject is the time taken, or that waits to show nothing happens, does not use
/// this. A wait that needs another number uses [`until_within`] and says why there.
pub const PATIENCE: Duration = Duration::from_mins(1);

/// How often the condition is asked. Not a wait: what the test waits for is the condition, and
/// the deadline decides only how long it takes to fail (`docs/testing.md`).
const INTERVAL: Duration = Duration::from_millis(10);

/// Whether this run is being asked how long its waits take.
static REPORTING: LazyLock<bool> = LazyLock::new(|| std::env::var_os("MUSTER_WAIT_LOG").is_some());

/// Says how long a wait took, when somebody asked.
///
/// Four cards have argued about whether a daemon-backed test is wedging or merely running out of
/// room, and every one of them argued from a stopwatch held around `cargo test` - which times the
/// build, the daemon and the wait together and cannot tell them apart. The number that settles it
/// is here and was being thrown away.
///
/// Off unless `MUSTER_WAIT_LOG` is set, because what makes it evidence is many runs rather than
/// one, and a line per wait on every gate run is noise nobody reads. `tools/wait-margins.py`
/// turns the lines into the distribution `docs/testing.md` asks for: a wedge shows as successes
/// in milliseconds and failures at exactly the allowance, and a deadline that is genuinely too
/// tight shows as a tail creeping up to it.
///
/// Tab-separated, and the description last, because it is the only field that can contain a
/// space. Its own tabs and newlines are flattened rather than escaped - what a reader needs from
/// it is which wait this was.
fn note(what: &str, waited: Duration, allowance: Duration) {
    if !*REPORTING {
        return;
    }
    let flat: String =
        what.chars().map(|c| if c.is_control() || c == '\t' { ' ' } else { c }).collect();
    eprintln!("wait\t{}\t{}\t{flat}", waited.as_millis(), allowance.as_millis());
}

/// Notes a wait that ended in time, and records it if it used more than half its allowance.
///
/// A test that gets that close passes here and times out on a slower machine, and until it does
/// nothing else says so. The gate names the closest at the end of a run (`tools/gate-report.py`),
/// from the JSON lines this adds to the file `MUSTER_SLOW_WAITS` names. A wait that runs out is
/// not recorded: its test fails, and says which wait it was.
pub(crate) fn wait_over(what: impl Display, waited: Duration, allowance: Duration) {
    let what = what.to_string();
    note(&what, waited, allowance);
    if waited <= allowance / 2 {
        return;
    }
    if let Some(path) = std::env::var_os("MUSTER_SLOW_WAITS") {
        let line = slow_wait(&binary_name(), &test_name(), &what, waited, allowance);
        // One write to a file opened for appending, so tests side by side never mix their lines.
        // The run it describes is worth more than the record, so a record that fails is dropped.
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut record| record.write_all(line.as_bytes()));
    }
}

fn slow_wait(
    binary: &str,
    test: &str,
    what: &str,
    waited: Duration,
    allowance: Duration,
) -> String {
    format!(
        "{{\"binary\":{},\"test\":{},\"waited_for\":{},\"waited_ms\":{},\"allowance_ms\":{}}}\n",
        json_string(binary),
        json_string(test),
        json_string(what),
        waited.as_millis(),
        allowance.as_millis()
    )
}

fn json_string(text: &str) -> String {
    let mut quoted = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => quoted.extend(['\\', c]),
            c if c.is_control() => quoted.extend(format!("\\u{:04x}", u32::from(c)).chars()),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

/// The test binary's name, without the hash cargo puts after it.
fn binary_name() -> String {
    let path = std::env::current_exe().unwrap_or_default();
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    name.rsplit_once('-').map_or(name.clone(), |(name, _)| name.to_string())
}

/// The test waiting: libtest names each test's thread after it. A thread the test started has no
/// such name, and then the test is known only where it has the process to itself.
fn test_name() -> String {
    let named = std::thread::current().name().filter(|name| *name != "main").map(str::to_string);
    named
        .or_else(|| std::env::args().skip_while(|argument| argument != "--exact").nth(1))
        .unwrap_or_else(|| "unknown test".to_string())
}

/// What was true instead, said at the moment the wait gives up.
///
/// A trait rather than an `Option<F>` so that both spellings read as an argument: `()` where
/// there is nothing to add beyond the name of the wait, and a closure where there is. The
/// closure runs only if the wait fails, so it is free to take a lock and format what it finds.
///
/// The point of it being in the signature at all is that a timeout which says a condition never
/// came true, and nothing about what was true instead, sends whoever hit it back to add exactly
/// this and run again.
pub trait Detail {
    fn detail(self) -> String;
}

impl Detail for () {
    fn detail(self) -> String {
        String::new()
    }
}

impl<F: FnOnce() -> String> Detail for F {
    fn detail(self) -> String {
        self()
    }
}

/// Waits for a condition, or fails naming it and whatever `detail` has to add.
pub fn until(what: &str, ready: impl FnMut() -> bool, detail: impl Detail) {
    until_within(what, PATIENCE, ready, detail);
}

/// The same, for a wait that genuinely needs longer or shorter than [`PATIENCE`].
///
/// Say why at the call site. An allowance with no reason beside it is the guesswork this module
/// exists to collect in one place.
pub fn until_within(
    what: &str,
    allowance: Duration,
    mut ready: impl FnMut() -> bool,
    detail: impl Detail,
) {
    let started = Instant::now();
    let deadline = started + allowance;
    while Instant::now() < deadline {
        if ready() {
            wait_over(what, started.elapsed(), allowance);
            return;
        }
        std::thread::sleep(INTERVAL);
    }
    note(what, started.elapsed(), allowance);
    let detail = detail.detail();
    let said = if detail.is_empty() { String::new() } else { format!("\n  {detail}") };
    panic!("timed out after {allowance:?} waiting for {what}.{said}");
}

/// Waits for an answer, and hands it back.
///
/// For a wait whose condition *is* the thing being waited for - the latest view, the pane a
/// daemon just made - so that a caller does not have to ask twice and explain to the reader why
/// the second ask cannot fail.
pub fn until_some<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    let deadline = started + PATIENCE;
    while Instant::now() < deadline {
        if let Some(answer) = ready() {
            wait_over(what, started.elapsed(), PATIENCE);
            return answer;
        }
        std::thread::sleep(INTERVAL);
    }
    note(what, started.elapsed(), PATIENCE);
    panic!("timed out after {PATIENCE:?} waiting for {what}, which never arrived");
}

/// Starts `command` and waits for it to exit, handing back how it exited.
///
/// `Child::wait` has no deadline, so a child that never exits stalls the whole suite at no CPU
/// and says nothing: a hook blocked reading a stdin nobody closes sat that way for 70 minutes.
pub fn until_exit(what: &str, command: &mut Command) -> ExitStatus {
    until_exit_within(what, PATIENCE, command)
}

/// The same, for a process that genuinely needs longer or shorter than [`PATIENCE`].
///
/// The command runs in a process group of its own, and a group still running at the deadline is
/// killed before the wait fails. The whole group, because killing a shell leaves the `cat` it
/// started for `$(cat)` blocked on the same stdin, and holding any pipe it inherited.
pub fn until_exit_within(what: &str, allowance: Duration, command: &mut Command) -> ExitStatus {
    let child = command.process_group(0).spawn().unwrap_or_else(|error| {
        panic!("{what} could not start: {error}");
    });
    let child = RefCell::new(child);
    let mut status = None;
    until_within(
        &format!("{what} to exit"),
        allowance,
        || {
            status = child.borrow_mut().try_wait().ok().flatten();
            status.is_some()
        },
        || {
            let mut child = child.borrow_mut();
            // SAFETY: killpg only sends a signal, to the group `process_group(0)` made for it.
            unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
            let _ = child.wait();
            format!(
                "It was still running and has been killed (pid {}).\n  Check what it reads \
                 that never ends: an inherited stdin is the usual one, so give it Stdio::null().",
                child.id()
            )
        },
    );
    status.expect("until_within returns only once the child has exited")
}

/// Waits for a file something in a pane was asked to write.
///
/// Non-empty rather than merely present, because a shell redirecting into a path creates it
/// before the command it is running has said anything.
pub fn until_file(path: &Path, what: &str) {
    until(
        what,
        || std::fs::read_to_string(path).is_ok_and(|text| !text.is_empty()),
        || {
            format!(
                "{} was never written.\n  Impact: the pane exists and is sitting at its own \
                 prompt, which looks exactly like a command that ran and printed nothing.",
                path.display()
            )
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_waits_line_is_json_whatever_the_wait_was_called() {
        let line = slow_wait(
            "daemon",
            "doorbell::a_wake",
            "p1 to say \"hi\\n\"\tand more\n",
            Duration::from_millis(31_500),
            Duration::from_mins(1),
        );
        assert_eq!(
            line,
            concat!(
                r#"{"binary":"daemon","test":"doorbell::a_wake","#,
                r#""waited_for":"p1 to say \"hi\\n\"\u0009and more\u000a","#,
                r#""waited_ms":31500,"allowance_ms":60000}"#,
                "\n"
            )
        );
    }
}
