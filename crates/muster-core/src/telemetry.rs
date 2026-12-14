//! Which of Muster's features are used, kept on this machine.
//!
//! Each writer - a daemon, the CLI, the app - appends typed events to a JSONL file of its own per
//! UTC month, in a directory it is handed. Nothing here finds a directory for itself, so a test
//! or a checkout's build writes only where it is told to.
//!
//! **What a person typed or read is never recorded, and neither is a name they gave anything but a
//! plugin or a harness.** No event holds free text: a field is a number, an enum, or a name whose
//! grammar ([`event`]) refuses a path, a URL, a sentence and a `--flag=value`. That grammar cannot
//! tell one plain word from another, so each name's type says where it may come from.

pub mod event;
mod files;
mod mirror;
mod reader;
mod recorder;

pub use event::{Envelope, TelemetryEvent};
pub use files::{
    DISABLED, Files, Header, Held, MAXIMUM_LINE_BYTES, Role, append_once, delete_before, header_of,
    held, open_to_read,
};
pub use mirror::{Cursor, Locked, Mirror, Part, is_kept};
pub use reader::{Contents, Skipped, each, read};
pub use recorder::Recorder;

/// The directory, inside the app's own, that holds what it gathered from other machines: one
/// directory for each, named by the identity Muster drew for that machine's daemon.
const GATHERED: &str = "remote";

/// `[telemetry]`: whether usage is recorded, and how much of it is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TelemetrySettings {
    pub enabled: bool,
    pub retain_days: u32,
    pub max_disk_mb: u32,
}

impl Default for TelemetrySettings {
    fn default() -> TelemetrySettings {
        TelemetrySettings { enabled: true, retain_days: 365, max_disk_mb: 256 }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use crate::diagnostics::clock::format_date;

    /// A directory of a test's own, deleted with it.
    #[derive(Debug)]
    pub(super) struct Scratch(PathBuf);

    impl Scratch {
        pub(super) fn new(name: &str) -> Scratch {
            let path = std::env::temp_dir()
                .join(format!("muster-telemetry-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Scratch(path)
        }

        pub(super) fn path(&self) -> &Path {
            &self.0
        }

        pub(super) fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Midnight UTC as a day begins, in milliseconds since the epoch.
    pub(super) fn at(year: u32, month: u32, day: u32) -> u64 {
        let wanted = format!("{year:04}-{month:02}-{day:02}");
        (20_000_i64..25_000)
            .map(|days| days * 86_400_000)
            .find(|ms| format_date(*ms) == wanted)
            .and_then(|ms| u64::try_from(ms).ok())
            .expect("a day between 2024 and 2038")
    }
}
