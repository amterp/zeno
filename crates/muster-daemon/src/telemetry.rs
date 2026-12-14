//! What this daemon records about how Muster is used (`[telemetry]`), in a directory beside its
//! socket. The `muster` commands run on this machine write files of their own there, and only
//! this daemon deletes any.

use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_core::telemetry::event::{ErrorCode, Setup, Subsystem};
use muster_core::telemetry::{Files, Recorder, Role, TelemetryEvent, TelemetrySettings};
use muster_daemon_proto as proto;
use muster_daemon_proto::install;

use crate::clock;

pub(crate) mod pull;

/// How long a daemon that is stopping waits for what it recorded to reach the disk.
pub(crate) const LAST_WRITE: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub(crate) struct Telemetry {
    files: Files,
    /// None until [`Telemetry::start`]: a daemon taking over leaves the directory to the one
    /// before it until it serves.
    recorder: OnceLock<Recorder>,
    known: Mutex<Known>,
}

/// What this daemon knows of how it is set up.
#[derive(Debug, Default)]
struct Known {
    settings: TelemetrySettings,
    /// Enabled and disabled, each in name order.
    plugins: Option<(Vec<String>, Vec<String>)>,
    harnesses: Option<Vec<String>>,
}

impl Known {
    /// None while something is not known yet.
    fn setup(&self) -> Option<Setup> {
        let (enabled, disabled) = self.plugins.as_ref()?;
        let harnesses = self.harnesses.as_ref()?;
        Some(
            Setup::default()
                .with_plugins(
                    enabled.iter().map(String::as_str),
                    disabled.iter().map(String::as_str),
                )
                .with_harnesses(harnesses.iter().map(String::as_str)),
        )
    }
}

impl Telemetry {
    pub(crate) fn beside(socket: &Path, settings: TelemetrySettings) -> Telemetry {
        let directory = install::telemetry_directory(socket);
        Telemetry {
            files: Files::new(&directory, Role::Daemon, install::INSTALL),
            recorder: OnceLock::new(),
            known: Mutex::new(Known { settings, ..Known::default() }),
        }
    }

    /// Takes the directory over, and records from here on.
    pub(crate) fn start(&self) {
        self.change(|known| {
            match Recorder::start(self.files.clone(), known.settings, clock::now_ms) {
                Ok(recorder) => {
                    let _ = self.recorder.set(recorder);
                }
                Err(error) => log::warn(
                    "daemon.telemetry.no_thread",
                    fields! {
                        "error" => error,
                        "impact" => "this daemon records nothing about how Muster is used, and \
                                     deletes no old records",
                        "check" => "whether the daemon is out of threads",
                    },
                ),
            }
        });
    }

    /// Never waits, so it can be called under any lock.
    pub(crate) fn record(&self, event: TelemetryEvent) {
        if let Some(recorder) = self.recorder.get() {
            recorder.record(event);
        }
    }

    /// Records that something Muster does for a person failed.
    pub(crate) fn failed(&self, subsystem: Subsystem, code: ErrorCode) {
        self.record(TelemetryEvent::FeatureError { subsystem, code });
    }

    pub(crate) fn configure(&self, settings: TelemetrySettings) {
        self.change(|known| {
            known.settings = settings;
            if let Some(recorder) = self.recorder.get() {
                recorder.configure(settings);
            }
        });
    }

    pub(crate) fn plugins_are(&self, mut enabled: Vec<String>, mut disabled: Vec<String>) {
        enabled.sort_unstable();
        disabled.sort_unstable();
        self.change(|known| known.plugins = Some((enabled, disabled)));
    }

    pub(crate) fn harnesses_are(&self, mut harnesses: Vec<String>) {
        harnesses.sort_unstable();
        self.change(|known| known.harnesses = Some(harnesses));
    }

    fn change(&self, change: impl FnOnce(&mut Known)) {
        let mut known = poison::lock(&self.known, "daemon.telemetry");
        change(&mut known);
        // Recorded under the lock, so that two changes are recorded in the order they were made.
        if let Some(recorder) = self.recorder.get()
            && let Some(setup) = known.setup()
        {
            recorder.record_setup(setup);
        }
    }

    pub(crate) fn directory(&self) -> &Path {
        self.files.directory()
    }

    pub(crate) fn flush(&self, within: Duration) -> bool {
        self.recorder.get().is_none_or(|recorder| recorder.flush(within))
    }
}

/// What a daemon's saved settings say of telemetry. Off until an app says, since the config file
/// this daemon cannot read may be one that turns it off.
pub(crate) fn settings_of(settings: &proto::Settings) -> TelemetrySettings {
    settings.telemetry.as_ref().map_or_else(
        || TelemetrySettings { enabled: false, ..TelemetrySettings::default() },
        |telemetry| TelemetrySettings {
            enabled: telemetry.enabled,
            retain_days: telemetry.retain_days,
            max_disk_mb: telemetry.max_disk_mb,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setup_is_not_known_until_both_plugins_and_harnesses_are() {
        let mut known = Known { plugins: Some((Vec::new(), Vec::new())), ..Known::default() };
        assert_eq!(known.setup(), None);
        known.harnesses = Some(Vec::new());
        assert!(known.setup().is_some());
    }
}
