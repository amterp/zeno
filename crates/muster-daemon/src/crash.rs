//! Telling an agent that crashed from one that quit, and finding what the system wrote about it.
//!
//! An agent is its shell's child, so the daemon never reaps it. What says how it ended is the
//! status its shell reports for the command that ran it ([`crate::command_status::Exit`]): 0 for
//! one that quit, 128 plus a signal's number for one a signal ended. Nothing here reads a screen
//! or a process; a pane whose shell never said a status reads as it did before there was a crash
//! state.

use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use crate::command_status::Exit;

/// What a shell reports for a command the person interrupted: 128 + SIGINT.
const INTERRUPTED: i32 = 130;

/// How old a command's exit status may be when detection sees its agent gone and still be that
/// agent's. Detection looks at an agent's process every few seconds, so the status arrives
/// first, by up to that long.
const EXIT_IS_THE_AGENTS_FOR_MS: u64 = 15_000;

/// How long the daemon goes on looking for a crash report. macOS writes one some seconds after
/// the crash: 19 s after it, for the report this was measured on.
pub(crate) const REPORT_SOUGHT_FOR_MS: u64 = 60_000;

/// How long between looks for a crash report.
pub(crate) const REPORT_LOOK_EVERY: Duration = Duration::from_secs(3);

/// How often a crashed pane is looked at for somebody having typed into it.
pub(crate) const TYPING_LOOKED_FOR_EVERY: Duration = Duration::from_secs(1);

/// How far before the daemon heard of a crash its report's file may have been written, which
/// allows for the two clocks being read at different moments.
const REPORT_WRITTEN_EARLY_MS: u64 = 5_000;

/// The largest crash report read. The ones measured are under 200 KB.
const REPORT_BYTES_MAX: u64 = 8 * 1024 * 1024;

/// The exit status of an agent that crashed, given how the last command in its pane ended. An
/// agent that quit (0), one the person interrupted, and one Muster's own restart ended or
/// another agent replaced did not crash; nor did one whose shell said nothing, or said it too
/// long ago to be about this agent.
pub(crate) fn crashed(exit: Option<Exit>, now_ms: u64, ended_by_muster: bool) -> Option<i32> {
    let exit = exit?;
    let fresh = now_ms.saturating_sub(exit.at_ms) <= EXIT_IS_THE_AGENTS_FOR_MS;
    (fresh && !ended_by_muster && exit.status != 0 && exit.status != INTERRUPTED)
        .then_some(exit.status)
}

/// The signal an exit status says ended the command, by name, or by number for one with no
/// name here. None for a status that is the command's own.
pub(crate) fn signal_name(status: i32) -> Option<String> {
    const NAMED: [(i32, &str); 13] = [
        (libc::SIGHUP, "SIGHUP"),
        (libc::SIGINT, "SIGINT"),
        (libc::SIGQUIT, "SIGQUIT"),
        (libc::SIGILL, "SIGILL"),
        (libc::SIGTRAP, "SIGTRAP"),
        (libc::SIGABRT, "SIGABRT"),
        (libc::SIGBUS, "SIGBUS"),
        (libc::SIGFPE, "SIGFPE"),
        (libc::SIGKILL, "SIGKILL"),
        (libc::SIGSEGV, "SIGSEGV"),
        (libc::SIGSYS, "SIGSYS"),
        (libc::SIGPIPE, "SIGPIPE"),
        (libc::SIGTERM, "SIGTERM"),
    ];
    let signal = status.checked_sub(128).filter(|signal| (1..=31).contains(signal))?;
    let named = NAMED.iter().find(|(number, _)| *number == signal).map(|(_, name)| *name);
    Some(named.map_or_else(|| format!("SIG{signal}"), str::to_string))
}

/// Whether the system writes a crash report for a process `signal` ended: the signals that say a
/// program faulted, and not the ones somebody sends to end one.
pub(crate) fn leaves_report(signal: &str) -> bool {
    matches!(signal, "SIGSEGV" | "SIGBUS" | "SIGABRT" | "SIGILL" | "SIGFPE" | "SIGTRAP" | "SIGSYS")
}

/// Where this system keeps a person's crash reports, when the daemon knows how to read them.
pub(crate) fn reports_directory() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty())?;
    Some(PathBuf::from(home).join("Library/Logs/DiagnosticReports"))
}

/// The crash report in `directory`, or in the `Retired` folder macOS moves submitted ones to,
/// that is about process `pid` and was written since the crash the daemon heard of at
/// `since_ms`. The newest, when a pid has been used twice.
///
/// A report is an `.ips` file: one line of JSON about the file, then a JSON document about the
/// process, whose `pid` is the one that crashed.
pub(crate) fn find_report(directory: &Path, pid: u32, since_ms: u64) -> Option<PathBuf> {
    let earliest =
        UNIX_EPOCH + Duration::from_millis(since_ms.saturating_sub(REPORT_WRITTEN_EARLY_MS));
    [directory.to_path_buf(), directory.join("Retired")]
        .iter()
        .filter_map(|folder| std::fs::read_dir(folder).ok())
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|extension| extension == "ips"))
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            let written = metadata.modified().ok()?;
            (metadata.is_file() && written >= earliest && metadata.len() <= REPORT_BYTES_MAX)
                .then(|| (written, entry.path()))
        })
        .filter(|(_, path)| reported_pid(path) == Some(pid))
        .max_by_key(|(written, _)| *written)
        .map(|(_, path)| path)
}

fn reported_pid(report: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(report).ok()?;
    let (_, body) = text.split_once('\n')?;
    let body: serde_json::Value = serde_json::from_str(body).ok()?;
    u32::try_from(body.get("pid")?.as_u64()?).ok()
}

/// A crash report still being looked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReportSearch {
    /// The process the report is about.
    pub(crate) pid: u32,
    /// When the daemon heard of the crash, which the search is timed from.
    pub(crate) since_ms: u64,
}

/// What one look for a crash report came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Looked {
    Found(PathBuf),
    /// None was written within [`REPORT_SOUGHT_FOR_MS`], or this system keeps none.
    GivenUp,
    NotYet,
}

impl ReportSearch {
    pub(crate) fn look(&self, directory: Option<&Path>, now_ms: u64) -> Looked {
        let Some(directory) = directory else { return Looked::GivenUp };
        match find_report(directory, self.pid, self.since_ms) {
            Some(found) => Looked::Found(found),
            None if now_ms.saturating_sub(self.since_ms) >= REPORT_SOUGHT_FOR_MS => Looked::GivenUp,
            None => Looked::NotYet,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// When a file was last written, in milliseconds since the Unix epoch.
    fn written_ms(path: &Path) -> u64 {
        let written = std::fs::metadata(path).unwrap().modified().unwrap();
        u64::try_from(written.duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap()
    }

    #[expect(clippy::unnecessary_wraps, reason = "what `crashed` takes")]
    fn exit(status: i32, at_ms: u64) -> Option<Exit> {
        Some(Exit { status, at_ms })
    }

    #[test]
    fn a_nonzero_status_heard_just_now_is_a_crash() {
        assert_eq!(crashed(exit(139, 1_000), 1_400, false), Some(139));
        assert_eq!(crashed(exit(1, 1_000), 1_000 + EXIT_IS_THE_AGENTS_FOR_MS, false), Some(1));
    }

    #[test]
    fn quitting_interrupting_and_musters_own_restart_are_not_crashes() {
        assert_eq!(crashed(exit(0, 1_000), 1_400, false), None, "/exit");
        assert_eq!(crashed(exit(130, 1_000), 1_400, false), None, "Ctrl-C");
        assert_eq!(crashed(exit(143, 1_000), 1_400, true), None, "a restart ended it");
        assert_eq!(crashed(None, 1_400, false), None, "its shell said nothing");
        let stale = 1_001 + EXIT_IS_THE_AGENTS_FOR_MS;
        assert_eq!(crashed(exit(139, 1_000), stale, false), None, "some earlier command's");
    }

    #[test]
    fn a_status_past_128_names_its_signal() {
        assert_eq!(signal_name(128 + libc::SIGSEGV).as_deref(), Some("SIGSEGV"));
        assert_eq!(signal_name(128 + libc::SIGKILL).as_deref(), Some("SIGKILL"));
        assert_eq!(signal_name(128 + libc::SIGBUS).as_deref(), Some("SIGBUS"));
        assert_eq!(signal_name(128 + 31).map(|name| name.starts_with("SIG")), Some(true));
        for own in [0, 1, 2, 127, 128, 160, 255] {
            assert_eq!(signal_name(own), None, "{own}");
        }
        assert!(leaves_report("SIGSEGV") && !leaves_report("SIGKILL") && !leaves_report("SIGTERM"));
    }

    /// A directory of this process's own for the test calling it, emptied.
    fn scratch(name: &str) -> PathBuf {
        static TAKEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let mut taken = TAKEN.lock().unwrap();
        assert!(!taken.iter().any(|held| held == name), "two tests use the directory {name}");
        taken.push(name.to_string());
        let dir = std::env::temp_dir().join(format!("muster-crash-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Retired")).unwrap();
        dir
    }

    /// A report shaped as macOS 26 writes one, cut to the fields that identify it.
    fn report(path: &Path, pid: u32) {
        let header = r#"{"app_name":"claude","timestamp":"2026-11-24 02:14:09.00 -0600","bug_type":"309","os_version":"macOS 26.4.1 (25E253)","name":"claude"}"#;
        let body = format!(
            "{{\n  \"captureTime\" : \"2026-11-24 02:13:50.5224 -0600\",\n  \"pid\" : {pid},\n  \
             \"procName\" : \"claude\",\n  \"parentPid\" : 411,\n  \
             \"exception\" : {{\"type\":\"EXC_BAD_ACCESS\",\"signal\":\"SIGSEGV\"}}\n}}\n"
        );
        std::fs::write(path, format!("{header}\n{body}")).unwrap();
    }

    #[test]
    fn the_report_about_the_process_is_found_in_either_folder() {
        let dir = scratch("found");
        report(&dir.join("node-2026-11-24-021409.ips"), 700);
        report(&dir.join("Retired/claude-2026-11-24-021409.ips"), 701);
        std::fs::write(dir.join("claude.diag"), "{}\n{\"pid\": 702}").unwrap();
        std::fs::write(dir.join("torn.ips"), "{\"app_name\":").unwrap();
        let since_ms = written_ms(&dir.join("torn.ips"));

        assert_eq!(find_report(&dir, 700, since_ms), Some(dir.join("node-2026-11-24-021409.ips")));
        assert_eq!(
            find_report(&dir, 701, since_ms),
            Some(dir.join("Retired/claude-2026-11-24-021409.ips"))
        );
        assert_eq!(find_report(&dir, 702, since_ms), None, "not a crash report");
        assert_eq!(find_report(&dir, 703, since_ms), None);
        assert_eq!(find_report(&dir.join("absent"), 700, since_ms), None);
    }

    #[test]
    fn a_report_from_before_the_crash_is_another_processs() {
        let dir = scratch("older");
        let path = dir.join("claude-2026-11-20-090000.ips");
        report(&path, 700);
        let later_ms = written_ms(&path) + REPORT_WRITTEN_EARLY_MS + 1_000;
        assert_eq!(find_report(&dir, 700, later_ms), None, "pid 700 of some days ago");
    }

    #[test]
    fn a_search_ends_with_the_report_or_once_its_time_is_up() {
        let dir = scratch("search");
        let marker = dir.join("marker.ips");
        std::fs::write(&marker, "").unwrap();
        let since_ms = written_ms(&marker);
        let search = ReportSearch { pid: 700, since_ms };

        assert_eq!(search.look(Some(&dir), since_ms + 1_000), Looked::NotYet, "not written yet");
        assert_eq!(search.look(Some(&dir), since_ms + REPORT_SOUGHT_FOR_MS), Looked::GivenUp);
        assert_eq!(search.look(None, since_ms), Looked::GivenUp, "nowhere to look");
        let path = dir.join("claude-2026-11-24-021409.ips");
        report(&path, 700);
        assert_eq!(search.look(Some(&dir), since_ms + 19_000), Looked::Found(path));
    }
}
