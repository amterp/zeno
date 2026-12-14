//! Requests and results for plugin I/O shared by the daemon and the offline host.

use std::collections::BTreeMap;
use std::time::Duration;

pub const EXEC_WORKERS: usize = 8;
pub const DEFAULT_EXEC_CONCURRENCY: usize = 8;
pub const DEFAULT_EXEC_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_EXEC_TIMEOUT: Duration = Duration::from_mins(5);
pub const MAX_EXEC_STDIN_BYTES: usize = 1024 * 1024;
pub const DEFAULT_EXEC_OUTPUT_BYTES: usize = 1024 * 1024;
pub const MAX_EXEC_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;

pub type ExecId = u64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exec {
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    pub stdin: Vec<u8>,
    pub timeout: Duration,
    pub max_output_bytes: usize,
    pub concurrency: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecResult {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub failure: Option<IoFailure>,
}

impl ExecResult {
    pub fn ok(&self) -> bool {
        self.exit_code == Some(0) && !self.timed_out && self.failure.is_none()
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
}

impl From<std::io::Error> for IoFailure {
    fn from(error: std::io::Error) -> Self {
        let reason = match error.kind() {
            std::io::ErrorKind::NotFound => "not_found",
            std::io::ErrorKind::PermissionDenied => "permission_denied",
            _ => "io_error",
        };
        Self { reason, error: Some(error.to_string()) }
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
