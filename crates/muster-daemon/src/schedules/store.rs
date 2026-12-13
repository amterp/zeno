//! The schedules as the daemon keeps them on disk, in `<socket stem>.schedules.json`.
//!
//! The file follows the rules of the session's state file (`persist.rs`): a field added later
//! gets `#[serde(default)]`, no field is renamed, and any other change raises [`VERSION`]. A
//! file from a newer daemon is left as it is, and a damaged one is moved aside.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use muster_daemon_proto as proto;
use serde::{Deserialize, Serialize};

use crate::persist;

pub(crate) const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    version: u32,
    schedules: Vec<Record>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Record {
    pub(crate) id: String,
    #[serde(default, skip_serializing_if = "Source::is_runtime")]
    pub(crate) source: Source,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source_install: Option<String>,
    pub(crate) when: When,
    pub(crate) catch_up_ms: u64,
    pub(crate) argv: Vec<String>,
    pub(crate) cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pane: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) window_socket: Option<String>,
    pub(crate) created_at_ms: u64,
    /// Absent once a schedule for one time has had it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) next_due_at_ms: Option<u64>,
    pub(crate) state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) running: Option<Running>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_run: Option<Ran>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_missed_at_ms: Option<u64>,
    #[serde(default)]
    pub(crate) missed_count: u64,
    #[serde(default)]
    pub(crate) skipped_running_count: u64,
    #[serde(default)]
    pub(crate) consecutive_failures: u64,
    /// How many runs it has started, which numbers each run's files.
    #[serde(default)]
    pub(crate) runs: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Source {
    #[default]
    Runtime,
    Config,
}

impl Source {
    fn is_runtime(&self) -> bool {
        *self == Self::Runtime
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum When {
    Once { at_ms: u64 },
    Cron(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Pending,
    Done,
    Failed,
    Missed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Trigger {
    Due,
    CatchUp,
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Running {
    pub(crate) run: u64,
    pub(crate) started_at_ms: u64,
    pub(crate) trigger: Trigger,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_field_names,
    reason = "ran_at_ms is the name the file and the wire give it"
)]
pub(crate) struct Ran {
    pub(crate) ran_at_ms: u64,
    pub(crate) finished_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) signal: Option<i32>,
    /// Why the command did not start, or why nothing is known of how it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) failure: Option<String>,
    #[serde(default)]
    pub(crate) stderr_tail: String,
    pub(crate) trigger: Trigger,
}

impl Ran {
    pub(crate) fn succeeded(&self) -> bool {
        self.exit_code == Some(0) && self.failure.is_none()
    }

    /// How the run ended, as a sentence's end: "exited 2", "was ended by signal 9".
    pub(crate) fn outcome(&self) -> String {
        match (&self.failure, self.exit_code, self.signal) {
            (Some(failure), _, _) => failure.clone(),
            (None, Some(code), _) => format!("exited {code}"),
            (None, None, Some(signal)) => format!("was ended by signal {signal}"),
            (None, None, None) => "ended without a status".to_string(),
        }
    }
}

impl Record {
    pub(crate) fn run_file_id(&self) -> Cow<'_, str> {
        match &self.source_install {
            Some(install) => Cow::Owned(format!("@{install}@{}", self.id)),
            None => Cow::Borrowed(&self.id),
        }
    }

    pub(crate) fn qualified_id(&self) -> Option<String> {
        self.source_install.as_ref().map(|install| format!("{} ({install})", self.id))
    }

    pub(crate) fn is_once(&self) -> bool {
        matches!(self.when, When::Once { .. })
    }

    /// When a schedule for one time came to its end, however it did.
    pub(crate) fn ended_at_ms(&self) -> Option<u64> {
        if self.state == State::Pending {
            return None;
        }
        self.last_run.as_ref().map(|ran| ran.finished_at_ms).max(self.last_missed_at_ms)
    }

    pub(crate) fn to_wire(&self, utc_offset_s: i32) -> proto::Schedule {
        use proto::schedule::{self, When as WireWhen};
        let trigger = |trigger: Trigger| -> i32 {
            match trigger {
                Trigger::Due => schedule::Trigger::Due,
                Trigger::CatchUp => schedule::Trigger::CatchUp,
                Trigger::Manual => schedule::Trigger::Manual,
            }
            .into()
        };
        proto::Schedule {
            id: self.id.clone(),
            source: match self.source {
                Source::Runtime => schedule::Source::Runtime,
                Source::Config => schedule::Source::Config,
            }
            .into(),
            source_install: self.source_install.clone(),
            when: Some(match &self.when {
                When::Once { at_ms } => WireWhen::OnceAtMs(*at_ms),
                When::Cron(cron) => WireWhen::Cron(cron.clone()),
            }),
            catch_up_ms: self.catch_up_ms,
            argv: self.argv.clone(),
            cwd: self.cwd.clone(),
            pane: self.pane.clone(),
            next_due_at_ms: self.next_due_at_ms,
            state: match self.state {
                State::Pending => schedule::State::Pending,
                State::Done => schedule::State::Done,
                State::Failed => schedule::State::Failed,
                State::Missed => schedule::State::Missed,
            }
            .into(),
            running: self.running.as_ref().map(|running| schedule::Running {
                started_at_ms: running.started_at_ms,
                trigger: trigger(running.trigger),
            }),
            last_run: self.last_run.as_ref().map(|ran| schedule::Ran {
                ran_at_ms: ran.ran_at_ms,
                finished_at_ms: ran.finished_at_ms,
                exit_code: ran.exit_code,
                signal: ran.signal,
                failure: ran.failure.clone(),
                stderr_tail: ran.stderr_tail.clone(),
                trigger: trigger(ran.trigger),
            }),
            last_missed_at_ms: self.last_missed_at_ms,
            missed_count: self.missed_count,
            skipped_running_count: self.skipped_running_count,
            consecutive_failures: self.consecutive_failures,
            created_at_ms: self.created_at_ms,
            utc_offset_s,
        }
    }
}

/// The file beside a daemon's socket: `~/.muster/daemon/<install>.schedules.json`.
pub(crate) fn path_for(socket: &Path) -> PathBuf {
    socket.with_extension("schedules.json")
}

/// Where each run's lock and result are, beside the socket: `<install>.schedules/`.
pub(crate) fn runs_for(socket: &Path) -> PathBuf {
    socket.with_extension("schedules")
}

/// What a daemon found where its schedules are kept.
#[derive(Debug, PartialEq)]
pub(crate) enum Loaded {
    Records(Vec<Record>),
    /// Written by a newer daemon, in a format this one cannot read.
    Newer(u32),
    /// Not a file this daemon could have written.
    Corrupt(String),
    /// There, and not readable.
    Unreadable(String),
}

pub(crate) fn load(path: &Path) -> Loaded {
    match std::fs::read(path) {
        Ok(bytes) => parse(&bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::symlink_metadata(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    Loaded::Records(Vec::new())
                }
                _ => Loaded::Unreadable(error.to_string()),
            }
        }
        Err(error) => Loaded::Unreadable(error.to_string()),
    }
}

fn parse(bytes: &[u8]) -> Loaded {
    #[derive(Deserialize)]
    struct Versioned {
        version: u32,
    }
    // The version first, on its own: a newer daemon's file may not parse as this one's at all,
    // and must still be told apart from a damaged one.
    let version = match serde_json::from_slice::<Versioned>(bytes) {
        Ok(versioned) => versioned.version,
        Err(error) => return Loaded::Corrupt(error.to_string()),
    };
    if version > VERSION {
        return Loaded::Newer(version);
    }
    match serde_json::from_slice::<Saved>(bytes) {
        Ok(saved) => {
            let mut ids = HashSet::new();
            for record in &saved.schedules {
                if let Some(why) = invalid(record) {
                    return Loaded::Corrupt(why);
                }
                if !ids.insert((&record.id, &record.source_install)) {
                    return Loaded::Corrupt(format!("schedule {} has a duplicate id", record.id));
                }
            }
            Loaded::Records(saved.schedules)
        }
        Err(error) => Loaded::Corrupt(error.to_string()),
    }
}

/// Why a record is not one this daemon could have written. Its id becomes a file name and its
/// command is run, so neither is taken on trust from a file somebody may have edited.
fn invalid(record: &Record) -> Option<String> {
    if let Err(why) = muster_core::schedule::check_id(&record.id) {
        return Some(why);
    }
    if record.argv.is_empty() {
        return Some(format!("schedule {} has no command", record.id));
    }
    match (record.source, &record.source_install) {
        (Source::Runtime, None) => {}
        (Source::Config, Some(install))
            if muster_core::schedule::check_id(install).is_ok()
                && !record.is_once()
                && record.state == State::Pending
                && record.pane.is_none() => {}
        _ => return Some(format!("schedule {} has an invalid source", record.id)),
    }
    if let When::Cron(cron) = &record.when
        && let Err(why) = muster_core::schedule::Cron::parse(cron)
    {
        return Some(format!("schedule {}: {why}", record.id));
    }
    None
}

pub(crate) fn save(path: &Path, records: &[Record]) -> std::io::Result<()> {
    let saved = Saved { version: VERSION, schedules: records.to_vec() };
    let bytes = serde_json::to_vec_pretty(&saved).map_err(std::io::Error::other)?;
    persist::write(path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Record {
        Record {
            id: "nightly".to_string(),
            source: Source::Runtime,
            source_install: None,
            when: When::Cron("0 3 * * *".to_string()),
            catch_up_ms: 3_600_000,
            argv: vec!["sh".to_string(), "-c".to_string(), "true".to_string()],
            cwd: "/tmp".to_string(),
            pane: Some("p1".to_string()),
            window_socket: None,
            created_at_ms: 1,
            next_due_at_ms: Some(2),
            state: State::Pending,
            running: Some(Running { run: 3, started_at_ms: 4, trigger: Trigger::CatchUp }),
            last_run: Some(Ran {
                ran_at_ms: 5,
                finished_at_ms: 6,
                exit_code: Some(2),
                signal: None,
                failure: None,
                stderr_tail: "no such file\n".to_string(),
                trigger: Trigger::Due,
            }),
            last_missed_at_ms: Some(7),
            missed_count: 8,
            skipped_running_count: 9,
            consecutive_failures: 10,
            runs: 3,
        }
    }

    #[test]
    fn what_is_saved_is_what_is_loaded() {
        let directory = super::super::scratch("store-1");
        let path = directory.as_path().join("daemon.schedules.json");
        assert_eq!(load(&path), Loaded::Records(Vec::new()));
        let once = Record {
            id: "s_abc123".to_string(),
            when: When::Once { at_ms: 99 },
            pane: None,
            running: None,
            last_run: None,
            ..record()
        };
        save(&path, &[record(), once.clone()]).unwrap();
        assert_eq!(load(&path), Loaded::Records(vec![record(), once]));
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &std::fs::metadata(&path).unwrap().permissions(),
        );
        assert_eq!(mode & 0o777, 0o600);
    }

    /// The format as version 1 wrote it. A change that stops this file loading needs a new
    /// version and a fixture of its own.
    #[test]
    fn the_first_version_of_the_file_still_loads() {
        let Loaded::Records(records) =
            parse(include_bytes!("../../tests/fixtures/schedules-v1.json"))
        else {
            panic!("the version 1 fixture did not load");
        };
        assert_eq!(records.len(), 3);
        assert_eq!(records[0], record());
        assert_eq!(records[1].when, When::Once { at_ms: 1_796_800_000_000 });
        assert_eq!(records[1].state, State::Failed);
        assert_eq!(
            records[1].last_run.as_ref().and_then(|ran| ran.failure.as_deref()),
            Some("could not be started: No such file or directory (os error 2)")
        );
        // A record with only the fields a first write always carries.
        assert_eq!(records[2].missed_count, 0);
        assert_eq!(records[2].pane, None);
        assert_eq!(records[2].next_due_at_ms, None);
        assert_eq!(records[2].state, State::Missed);
    }

    #[test]
    fn a_newer_or_damaged_file_is_told_apart_from_an_empty_one() {
        assert_eq!(parse(br#"{"version": 2, "schedules": "anything"}"#), Loaded::Newer(2));
        assert!(matches!(parse(b"{"), Loaded::Corrupt(_)));
        assert!(matches!(parse(br#"{"schedules": []}"#), Loaded::Corrupt(_)));
        let edited = |change: fn(&mut Record)| {
            let mut record = record();
            change(&mut record);
            let saved = Saved { version: VERSION, schedules: vec![record] };
            parse(&serde_json::to_vec(&saved).unwrap())
        };
        assert!(matches!(edited(|record| record.id = "../x".to_string()), Loaded::Corrupt(_)));
        assert!(matches!(edited(|record| record.argv.clear()), Loaded::Corrupt(_)));
        assert!(matches!(
            edited(|record| record.when = When::Cron("often".to_string())),
            Loaded::Corrupt(_)
        ));
    }
}
