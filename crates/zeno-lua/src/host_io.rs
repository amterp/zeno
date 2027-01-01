//! Requests and results for plugin I/O shared by the daemon and the offline host.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use zeno_core::file_ref::FileRef;

use crate::crew::StateId;
use crate::host::Host;

pub const EXEC_WORKERS: usize = 8;
pub const DEFAULT_EXEC_CONCURRENCY: usize = 8;
/// How many programs of one pane run at once, so that a stuck pane leaves its plugin's others room.
pub const PANE_EXEC_CONCURRENCY: usize = 2;
pub const DEFAULT_EXEC_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_EXEC_TIMEOUT: Duration = Duration::from_mins(5);
pub const MAX_EXEC_STDIN_BYTES: usize = 1024 * 1024;
pub const DEFAULT_EXEC_OUTPUT_BYTES: usize = 1024 * 1024;
pub const MAX_EXEC_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;

/// A program a Lua state started or watches. It names the state, so that whoever hears of the
/// program knows whom to tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProgramId {
    pub(crate) state: StateId,
    pub(crate) number: u64,
}

pub type ExecId = ProgramId;
pub type ProcessId = ProgramId;

static LAST_PROGRAM: AtomicU64 = AtomicU64::new(0);

impl ProgramId {
    /// The id of a program that no state started.
    pub const OF_NO_STATE: ProgramId = ProgramId { state: StateId(0), number: 0 };

    /// A new program of `state`. No two in one process have the same number.
    pub fn next(state: StateId) -> ProgramId {
        ProgramId { state, number: LAST_PROGRAM.fetch_add(1, Ordering::Relaxed) + 1 }
    }

    pub fn state(self) -> StateId {
        self.state
    }

    pub fn is_of_the_state_of(self, other: ProgramId) -> bool {
        self.state == other.state
    }
}

impl std::fmt::Display for ProgramId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.number.fmt(formatter)
    }
}

pub const DEFAULT_MAX_SPAWNS: u32 = 32;
pub const DEFAULT_SPAWN_COALESCE: Duration = Duration::from_millis(500);
pub const MAX_SPAWN_COALESCE: Duration = Duration::from_secs(10);
pub const DEFAULT_SPAWN_BATCH_BYTES: usize = 4096;
pub const MAX_SPAWN_BATCH_BYTES: usize = 65_536;
pub const DEFAULT_SPAWN_LINE_BYTES: usize = 16_384;
pub const MAX_SPAWN_LINE_BYTES: usize = 65_536;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpawnStreams {
    #[default]
    Stdout,
    Stderr,
    Both,
}

impl SpawnStreams {
    pub fn includes(self, stream: OutputStream) -> bool {
        matches!(
            (self, stream),
            (Self::Both, _)
                | (Self::Stdout, OutputStream::Stdout)
                | (Self::Stderr, OutputStream::Stderr)
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputStream {
    Stdout,
    Stderr,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spawn {
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    /// Where it runs on another machine, in place of `cwd`.
    pub directory: Option<FileRef>,
    pub env: BTreeMap<String, String>,
    pub await_start: bool,
    pub streams: SpawnStreams,
    pub pattern: Option<String>,
    pub coalesce: Duration,
    pub max_batch_bytes: usize,
    pub max_line_bytes: usize,
    /// Whether no line may be dropped. The program waits instead while its lines are not taken, and
    /// each batch is of one stream.
    pub keeps_all: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnBatch {
    pub lines: Vec<Vec<u8>>,
    /// Neither stream alone accounts for a mixed batch.
    pub stream: Option<OutputStream>,
    pub dropped: u64,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpawnExit {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub reason: Option<&'static str>,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PidWatch {
    pub pid: i32,
    pub expected_start_time_ns: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PidInfo {
    pub pid: i32,
    pub start_time_ns: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PidExit {
    pub pid: i32,
    pub already_gone: bool,
    pub reason: Option<&'static str>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ProcessEvent {
    SpawnStarted(ProcessId, Result<(), IoFailure>),
    Lines(ProcessId, Vec<SpawnBatch>),
    SpawnExited(ProcessId, SpawnExit),
    PidExited(ProcessId, PidExit),
}

impl ProcessEvent {
    pub fn id(&self) -> ProcessId {
        match self {
            Self::SpawnStarted(id, _)
            | Self::Lines(id, _)
            | Self::SpawnExited(id, _)
            | Self::PidExited(id, _) => *id,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchingPid {
    pub info: PidInfo,
    pub immediate_exit: Option<PidExit>,
}

impl WatchingPid {
    pub fn observed(watch: PidWatch, start_time_ns: Option<u64>) -> Self {
        let reason = match (start_time_ns, watch.expected_start_time_ns) {
            (None, _) => Some("gone"),
            (Some(start), Some(expected)) if start != expected => Some("pid_reused"),
            _ => None,
        };
        Self {
            info: PidInfo { pid: watch.pid, start_time_ns },
            immediate_exit: reason.map(|reason| PidExit {
                pid: watch.pid,
                already_gone: true,
                reason: Some(reason),
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exec {
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    /// Where it runs on another machine, in place of `cwd`.
    pub directory: Option<FileRef>,
    pub env: BTreeMap<String, String>,
    pub stdin: Vec<u8>,
    pub pattern: Option<String>,
    pub timeout: Duration,
    pub max_output_bytes: usize,
    /// How many programs of its plugin may run at once.
    pub concurrency: usize,
    /// How many programs of the Lua state that starts it may run at once, where that is fewer.
    pub state_concurrency: Option<usize>,
}

/// How much of a line of stderr becomes a program's error.
const MAX_ERROR_CHARS: usize = 300;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecResult {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub timed_out: bool,
    pub matched: Option<bool>,
    pub duration_ms: u64,
    pub failure: Option<IoFailure>,
}

impl ExecResult {
    pub fn ok(&self) -> bool {
        self.exit_code == Some(0) && !self.timed_out && self.failure.is_none()
    }

    /// What went wrong, fit to show. None for a program that ended well or by its `match`.
    pub fn error(&self) -> Option<String> {
        if let Some(failure) = &self.failure {
            return failure.clone().worded().error;
        }
        if self.ok() || self.matched == Some(true) {
            return None;
        }
        if self.timed_out {
            return Some("it ran out of time".to_string());
        }
        let stderr = String::from_utf8_lossy(&self.stderr);
        let said = stderr.lines().map(str::trim).rfind(|line| !line.is_empty());
        Some(match (said, self.exit_code, self.signal) {
            (Some(said), ..) => said.chars().take(MAX_ERROR_CHARS).collect(),
            (None, Some(code), _) => format!("it ended with exit code {code}"),
            (None, None, Some(signal)) => format!("signal {signal} ended it"),
            (None, None, None) => "it failed and did not say why".to_string(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IoFailure {
    pub reason: &'static str,
    pub error: Option<String>,
}

impl IoFailure {
    pub fn new(reason: &'static str) -> Self {
        Self { reason, error: None }
    }

    /// With words for a person, where it has only a reason.
    #[must_use]
    pub fn worded(self) -> Self {
        let Self { reason, error } = self;
        let error = error.filter(|error| !error.is_empty()).unwrap_or_else(|| {
            let words = match reason {
                "callback_disabled" => "Its callback failed too often and is off.",
                "cancelled" => "It was cancelled.",
                "exec_limit" => "Too many programs of this plugin are waiting already.",
                "exec_unavailable" | "spawn_unavailable" => "Programs cannot be run here.",
                "far_limit" => "That machine is doing too much for this one already.",
                "file_limit" => {
                    "Too many file calls that this plugin gave up still wait for their disk."
                }
                "home_unavailable" => "The home directory is not known.",
                "invalid_match" => "The pattern is not a regular expression.",
                "invalid_path" => "The path is not one a file can have.",
                "match_too_large" => "The pattern is too long.",
                "not_found" => "No such file or directory.",
                "not_regular" => "It is not a regular file.",
                "permission_denied" => "Permission denied.",
                "spawn_limit" => "This plugin runs too many programs already.",
                "too_large" => "The file is too large.",
                _ => "It failed.",
            };
            words.to_string()
        });
        Self { reason, error: Some(error) }
    }

    pub fn from_error(error: &std::io::Error) -> Self {
        let reason = match error.kind() {
            std::io::ErrorKind::NotFound => "not_found",
            std::io::ErrorKind::PermissionDenied => "permission_denied",
            _ => "io_error",
        };
        let error = match error.raw_os_error() {
            Some(_) if reason != "io_error" => return Self::new(reason).worded(),
            Some(number) => {
                let said = error.to_string();
                format!("{}.", said.trim_end_matches(&format!(" (os error {number})")))
            }
            None => error.to_string(),
        };
        Self { reason, error: Some(error) }
    }
}

impl From<std::io::Error> for IoFailure {
    fn from(error: std::io::Error) -> Self {
        Self::from_error(&error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteFile {
    pub atomic: bool,
    pub append: bool,
    pub create_parents: bool,
}

impl Default for WriteFile {
    fn default() -> Self {
        Self { atomic: true, append: false, create_parents: false }
    }
}

/// A call on one file, which the file's machine carries out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileCall {
    Read { file: FileRef, max_bytes: usize },
    Write { file: FileRef, content: Vec<u8>, options: WriteFile },
    Stat { file: FileRef },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileAnswer {
    Read(Vec<u8>),
    /// So many bytes were written.
    Written(usize),
    /// None when nothing is there.
    Stat(Option<FileStat>),
}

/// What a copy came to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilesCopied {
    /// Where each file is now, in the order they were given. Those that arrived, on a failure.
    pub files: Vec<FileRef>,
    pub failure: Option<IoFailure>,
}

pub type CopyDone = Box<dyn FnOnce(FilesCopied) + Send>;

/// What a list of [`Host::open_list`] shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileList {
    /// The entries of a directory.
    Entries,
    /// The lines of a file. One of this machine keeps up as the file grows if it is to `follow`.
    Lines { follow: bool },
}

/// Called when a list has something newer to show.
pub type Wake = Box<dyn Fn() + Send + Sync>;

pub type FileDone = Box<dyn FnOnce(Result<FileAnswer, IoFailure>) + Send>;

impl FileCall {
    pub fn file(&self) -> &FileRef {
        match self {
            FileCall::Read { file, .. }
            | FileCall::Write { file, .. }
            | FileCall::Stat { file } => file,
        }
    }

    /// Makes the call on the machine of `host`, and waits for it.
    pub(crate) fn make_here(self, host: &(impl Host + ?Sized)) -> Result<FileAnswer, IoFailure> {
        match self {
            FileCall::Read { file, max_bytes } => {
                host.read_file(&file.path, max_bytes).map(FileAnswer::Read)
            }
            FileCall::Write { file, content, options } => host
                .write_file(&file.path, &content, options)
                .map(|()| FileAnswer::Written(content.len())),
            FileCall::Stat { file } => host.stat_file(&file.path).map(FileAnswer::Stat),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStat {
    pub kind: &'static str,
    pub size_bytes: u64,
    pub modified_at_ms: Option<i64>,
}

pub fn expand_home(path: &str, home: &str) -> String {
    if path == "~" {
        home.to_owned()
    } else if let Some(rest) = path.strip_prefix("~/") {
        format!("{}/{rest}", home.trim_end_matches('/'))
    } else {
        path.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Error, ErrorKind};

    use super::*;

    #[test]
    fn an_error_of_the_system_is_said_in_words_and_without_its_number() {
        let said = |error: Error| IoFailure::from_error(&error).error.unwrap();
        assert_eq!(said(Error::from_raw_os_error(libc::EACCES)), "Permission denied.");
        assert_eq!(said(Error::from_raw_os_error(libc::ENOENT)), "No such file or directory.");
        assert_eq!(said(Error::from_raw_os_error(libc::EISDIR)), "Is a directory.");
        let named = "could not start `tool`: No such file or directory (os error 2)";
        assert_eq!(said(Error::new(ErrorKind::NotFound, named)), named);
    }
}
