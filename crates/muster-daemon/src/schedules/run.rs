//! One run of a schedule's command, in a process of its own: `muster-daemon run-schedule`.
//!
//! The daemon does not run the command itself. A daemon that is replaced, restarted or killed
//! while a command runs could not say afterwards how it ended, since only a process's parent
//! is told its exit status. So the daemon starts this runner, which starts the command, waits
//! for it, and writes how it ended to a file any daemon can read.
//!
//! Two files per run, in `<socket stem>.schedules/`:
//!
//! - `<id>.<run>.lock`, which the daemon creates and locks, and hands to the runner as its
//!   standard input. The lock is held for as long as the runner lives, so a daemon that finds
//!   it free and no result knows the runner died.
//! - `<id>.<run>.result`, which the runner writes under another name and renames into place
//!   just before it exits.

use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use serde::{Deserialize, Serialize};

/// How much of the end of a command's standard error is kept.
pub(crate) const STDERR_TAIL_BYTES: usize = 4096;

const SUBCOMMAND: &str = "run-schedule";

/// How a run ended, as the runner writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Result {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) signal: Option<i32>,
    /// Why the command did not start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) failure: Option<String>,
    #[serde(default)]
    pub(crate) stderr_tail: String,
    /// How long the command ran. A length and not a time of day: the daemon's clock is the
    /// only one a schedule's times are read from.
    pub(crate) ran_for_ms: u64,
}

/// The files of one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Files {
    pub(crate) lock: PathBuf,
    pub(crate) result: PathBuf,
}

impl Files {
    pub(crate) fn of(runs: &Path, id: &str, run: u64) -> Files {
        Files {
            lock: runs.join(format!("{id}.{run}.lock")),
            result: runs.join(format!("{id}.{run}.result")),
        }
    }

    pub(crate) fn remove(&self) {
        let _ = std::fs::remove_file(&self.lock);
        let _ = std::fs::remove_file(&self.result);
        let _ = std::fs::remove_file(temporary(&self.result));
    }
}

fn temporary(result: &Path) -> PathBuf {
    let mut temporary = result.as_os_str().to_owned();
    temporary.push(".tmp");
    PathBuf::from(temporary)
}

/// What to run, and as what.
#[derive(Debug)]
pub(crate) struct Starting<'a> {
    /// The daemon's own executable, which is the runner.
    pub(crate) runner: &'a Path,
    pub(crate) argv: &'a [String],
    pub(crate) cwd: &'a str,
    pub(crate) environment: &'a [(OsString, OsString)],
}

/// Starts a run. The runner is this daemon's child until it or the daemon ends; the caller
/// keeps the handle only to reap it.
pub(crate) fn start(
    files: &Files,
    starting: &Starting<'_>,
) -> std::io::Result<std::process::Child> {
    if let Some(runs) = files.lock.parent() {
        std::fs::create_dir_all(runs)?;
    }
    files.remove();
    let lock = std::os::unix::fs::OpenOptionsExt::mode(
        File::options().read(true).write(true).create(true).truncate(true),
        0o600,
    )
    .open(&files.lock)?;
    lock.lock()?;
    Command::new(starting.runner)
        .arg(SUBCOMMAND)
        .arg(&files.result)
        .arg(starting.cwd)
        .arg("--")
        .args(starting.argv)
        .env_clear()
        .envs(starting.environment.iter().map(|(name, value)| (name, value)))
        // The lock travels as the runner's standard input: the one descriptor a child is sure
        // to be given, and one the runner never reads.
        .stdin(Stdio::from(lock))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// What is known of a run from its files.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    Running,
    Ended(Result),
    /// The runner is gone and left no result.
    Lost(&'static str),
}

pub(crate) fn standing(files: &Files) -> Standing {
    let read =
        || -> Option<Result> { serde_json::from_slice(&std::fs::read(&files.result).ok()?).ok() };
    if let Some(result) = read() {
        return Standing::Ended(result);
    }
    let Ok(lock) = File::open(&files.lock) else {
        return Standing::Lost("the daemon stopped before the command started");
    };
    match lock.try_lock() {
        // The runner writes its result before it lets the lock go, so a result that was not
        // there a moment ago may be there now.
        Ok(()) => read().map_or(
            Standing::Lost(
                "the run ended without saying how: it was killed, or the machine \
                            restarted while it ran",
            ),
            Standing::Ended,
        ),
        Err(_) => Standing::Running,
    }
}

/// `muster-daemon run-schedule <result file> <directory> -- <command...>`.
pub(crate) fn runner(mut given: impl Iterator<Item = OsString>) -> ExitCode {
    let (Some(result), Some(cwd), Some(separator)) = (given.next(), given.next(), given.next())
    else {
        return usage();
    };
    let argv: Vec<OsString> = given.collect();
    if separator != "--" || argv.is_empty() {
        return usage();
    }
    // A session of its own, so that nothing sent to the daemon's process group reaches the
    // command, and the command has no terminal to stop on.
    // SAFETY: setsid takes no arguments and changes only this process's session.
    unsafe { libc::setsid() };
    carry_out(Path::new(&result), Path::new(&cwd), &argv)
}

/// Runs the command and writes how it ended, under another name first so that the result is
/// never found half written.
fn carry_out(result: &Path, cwd: &Path, argv: &[OsString]) -> ExitCode {
    let ended = run(argv, cwd);
    let written = serde_json::to_vec(&ended)
        .map_err(std::io::Error::other)
        .and_then(|bytes| std::fs::write(temporary(result), bytes))
        .and_then(|()| std::fs::rename(temporary(result), result));
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("muster-daemon: could not write {}: {error}", result.display());
            ExitCode::FAILURE
        }
    }
}

fn usage() -> ExitCode {
    eprintln!(
        "muster-daemon: {SUBCOMMAND} is run by the daemon, as \
         `{SUBCOMMAND} <result file> <directory> -- <command...>`"
    );
    ExitCode::from(2)
}

#[allow(
    clippy::disallowed_methods,
    reason = "the runner is not the daemon: it has no clock to hold"
)]
fn run(argv: &[OsString], cwd: &Path) -> Result {
    let started = std::time::Instant::now();
    let ran_for_ms = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let spawned = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => {
            return Result {
                exit_code: None,
                signal: None,
                failure: Some(format!("could not be started: {error}")),
                stderr_tail: String::new(),
                ran_for_ms: ran_for_ms(),
            };
        }
    };
    let stderr_tail = child.stderr.take().map(tail).unwrap_or_default();
    let (exit_code, signal, failure) = match child.wait() {
        Ok(status) => (status.code(), status.signal(), None),
        Err(error) => (None, None, Some(format!("could not be waited for: {error}"))),
    };
    Result { exit_code, signal, failure, stderr_tail, ran_for_ms: ran_for_ms() }
}

/// Reads to the end, keeping the last [`STDERR_TAIL_BYTES`].
fn tail(mut from: impl Read) -> String {
    let mut kept: Vec<u8> = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                kept.extend_from_slice(&buffer[..read]);
                if kept.len() > STDERR_TAIL_BYTES {
                    kept.drain(..kept.len() - STDERR_TAIL_BYTES);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    // Cut on a character, so that a tail starting mid-character does not open with U+FFFD.
    let start = kept.iter().position(|byte| byte & 0xC0 != 0x80).unwrap_or(kept.len());
    String::from_utf8_lossy(&kept[start..]).into_owned()
}

/// Removes every file in `runs` that belongs to no run in `kept`, unless its runner still
/// lives: a run whose schedule was cancelled is left to end, and its files go once it has.
/// Says whether any such runner is still going.
pub(crate) fn sweep(runs: &Path, kept: &[Files]) -> bool {
    let Ok(entries) = std::fs::read_dir(runs) else { return false };
    let mut live = false;
    for path in entries.flatten().map(|entry| entry.path()) {
        let name = path.to_string_lossy();
        let stem =
            [".lock", ".result.tmp", ".result"].iter().find_map(|suffix| name.strip_suffix(suffix));
        let Some(stem) = stem else {
            let _ = std::fs::remove_file(&path);
            continue;
        };
        let files = Files {
            lock: PathBuf::from(format!("{stem}.lock")),
            result: PathBuf::from(format!("{stem}.result")),
        };
        if kept.contains(&files) {
            continue;
        }
        if File::open(&files.lock).is_ok_and(|lock| lock.try_lock().is_err()) {
            live = true;
        } else {
            files.remove();
        }
    }
    live
}

/// Writes a result as the runner would, for a test that stands in for one.
#[cfg(test)]
pub(crate) fn write_result(files: &Files, result: &Result) {
    crate::persist::write(&files.result, &serde_json::to_vec(result).unwrap()).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(directory: &Path, id: &str, run: u64) -> Files {
        Files::of(directory, id, run)
    }

    /// What a run with no runner comes to. A test beside this one that starts a program holds
    /// every open file, a lock among them, for the moment between its fork and its exec.
    fn at_rest(files: &Files) -> Standing {
        loop {
            match standing(files) {
                Standing::Running => std::thread::yield_now(),
                rest => return rest,
            }
        }
    }

    #[test]
    fn a_tail_is_the_end_of_what_was_written_cut_on_a_character() {
        assert_eq!(tail(&b"short\n"[..]), "short\n");
        let long = "x".repeat(STDERR_TAIL_BYTES * 3) + "the end";
        let kept = tail(long.as_bytes());
        assert_eq!(kept.len(), STDERR_TAIL_BYTES);
        assert!(kept.ends_with("the end"));
        // "é" is two bytes, so the last 4096 bytes of this begin in the middle of one.
        let split = format!("{}x", "é".repeat(STDERR_TAIL_BYTES));
        let kept = tail(split.as_bytes());
        assert_eq!(kept.len(), STDERR_TAIL_BYTES - 1);
        assert!(kept.starts_with('é') && kept.ends_with('x'));
    }

    #[test]
    fn a_command_is_run_and_how_it_ended_is_kept() {
        let directory = super::super::scratch("run-2");
        let sh =
            |script: &str| run(&["sh".into(), "-c".into(), script.into()], directory.as_path());
        let ok = sh("exit 0");
        assert_eq!((ok.exit_code, ok.signal, ok.failure), (Some(0), None, None));
        let failed = sh("echo why >&2; pwd >&2; exit 3");
        assert_eq!(failed.exit_code, Some(3));
        let here = directory.as_path().canonicalize().unwrap();
        assert_eq!(failed.stderr_tail, format!("why\n{}\n", here.display()));
        let killed = sh("kill -9 $$");
        assert_eq!((killed.exit_code, killed.signal), (None, Some(9)));
        let missing = run(&["/no/such/program".into()], directory.as_path());
        assert!(missing.failure.unwrap().starts_with("could not be started: "));
    }

    #[test]
    fn a_run_is_known_by_its_files() {
        let directory = super::super::scratch("run-3");
        let files = files(directory.as_path(), "nightly", 1);
        assert!(matches!(standing(&files), Standing::Lost(why) if why.contains("before")));

        let lock = File::create(&files.lock).unwrap();
        lock.lock().unwrap();
        assert_eq!(standing(&files), Standing::Running);
        drop(lock);
        assert!(matches!(at_rest(&files), Standing::Lost(why) if why.contains("without")));

        let result = Result {
            exit_code: Some(2),
            signal: None,
            failure: None,
            stderr_tail: "no\n".to_string(),
            ran_for_ms: 5,
        };
        write_result(&files, &result);
        assert_eq!(standing(&files), Standing::Ended(result));
    }

    #[test]
    fn a_sweep_removes_what_no_run_owns_and_leaves_a_live_run_alone() {
        let directory = super::super::scratch("run-4");
        let runs = directory.as_path();
        let kept = files(runs, "kept", 1);
        let ended = files(runs, "ended", 2);
        let live = files(runs, "live", 3);
        for files in [&kept, &ended, &live] {
            File::create(&files.lock).unwrap();
            File::create(&files.result).unwrap();
        }
        File::create(temporary(&ended.result)).unwrap();
        File::create(runs.join("orphan.9.result")).unwrap();
        let held = File::open(&live.lock).unwrap();
        held.lock().unwrap();

        assert!(sweep(runs, std::slice::from_ref(&kept)));
        let mut left: Vec<String> = std::fs::read_dir(runs)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["kept.1.lock", "kept.1.result", "live.3.lock", "live.3.result"]);

        drop(held);
        while sweep(runs, std::slice::from_ref(&kept)) {
            std::thread::yield_now();
        }
        assert_eq!(std::fs::read_dir(runs).unwrap().count(), 2);
    }

    #[test]
    fn the_runner_writes_how_its_command_ended_and_frees_the_lock() {
        let directory = super::super::scratch("run-5");
        let files = files(directory.as_path(), "once", 1);
        let lock = File::create(&files.lock).unwrap();
        lock.lock().unwrap();
        let argv: [OsString; 3] = ["sh".into(), "-c".into(), "echo gone >&2; exit 7".into()];
        let code = carry_out(&files.result, directory.as_path(), &argv);
        assert_eq!(code, ExitCode::SUCCESS);
        drop(lock);
        let Standing::Ended(result) = standing(&files) else { panic!("no result") };
        assert_eq!((result.exit_code, result.stderr_tail.as_str()), (Some(7), "gone\n"));
        assert!(!temporary(&files.result).exists());
    }
}
