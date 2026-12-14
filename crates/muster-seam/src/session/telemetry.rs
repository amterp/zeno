//! What the app records about how Muster is used (`[telemetry]`), in the directory Startup names.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use muster_core::config::Config;
use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_core::input::{Action, Bindings};
use muster_core::telemetry::event::{
    ActionRef, ActionSource, CoreAction, ErrorCode, Outcome, Setup, Subsystem,
};
use muster_core::telemetry::{Files, Recorder, Role, TelemetryEvent};
use muster_daemon_proto::install::INSTALL;

/// How long a quit waits for what was recorded to reach the disk.
const LAST_WRITE: Duration = Duration::from_millis(100);

static TELEMETRY: Mutex<Telemetry> = Mutex::new(Telemetry { directory: None, recorder: None });

struct Telemetry {
    /// None records nothing.
    directory: Option<PathBuf>,
    /// None until a config has been read. A file that cannot be read may be one that turns
    /// recording off.
    recorder: Option<Recorder>,
}

pub(crate) fn set_directory(directory: &str) {
    let directory = (!directory.is_empty()).then(|| PathBuf::from(directory));
    *poison::lock(&TELEMETRY, "telemetry") = Telemetry { directory, recorder: None };
}

/// Takes the settings in `config`, and records how it sets the app up if that is news.
pub(crate) fn configured(config: &Config) {
    let mut telemetry = poison::lock(&TELEMETRY, "telemetry");
    if let Some(recorder) = &telemetry.recorder {
        recorder.configure(config.telemetry);
    } else {
        let Some(directory) = &telemetry.directory else { return };
        let files = Files::new(directory, Role::App, INSTALL);
        match Recorder::start(files, config.telemetry, super::now_ms) {
            Ok(recorder) => telemetry.recorder = Some(recorder),
            Err(error) => log::warn(
                "app.telemetry.no_thread",
                fields! {
                    "error" => error,
                    "impact" => "the app records nothing about how it is used, and deletes no \
                                 old records, until the config is next reloaded",
                    "check" => "whether this process is out of threads",
                },
            ),
        }
    }
    if let Some(recorder) = &telemetry.recorder {
        recorder.record_setup(setup(config));
    }
    if let Some(directory) = &telemetry.directory {
        super::telemetry_gather::configured(directory, config.telemetry);
    }
}

pub(crate) fn record(event: TelemetryEvent) {
    if let Some(recorder) = &poison::lock(&TELEMETRY, "telemetry").recorder {
        recorder.record(event);
    }
}

/// Records that something Muster does for a person failed.
pub(crate) fn failed(subsystem: Subsystem, code: ErrorCode) {
    record(TelemetryEvent::FeatureError { subsystem, code });
}

/// Records an action the person picked in a window, by the name its menu item carries. A name
/// that is neither one of Muster's actions nor one an attached daemon's plugins register is not
/// recorded.
pub(crate) fn action_picked(name: &str, source: ActionSource) {
    // The omni bar's are spelled `core.zoom`, and `core.split_right@<machine>` for one onto a
    // machine, whose name is the person's.
    let core = name
        .strip_prefix("core.")
        .map_or(name, |core| core.split_once('@').map_or(core, |(action, _machine)| action));
    let action = Action::parse(core)
        .map(|action| ActionRef::Core(CoreAction(action)))
        .or_else(|| super::registers_plugin_action(name).then(|| ActionRef::of_plugin(name))?);
    if let Some(action) = action {
        record(TelemetryEvent::Action { action, source, outcome: None, pane_kind: None });
    }
}

/// Records a core action a program ran over the command socket. The daemon that runs a plugin's
/// action records that one.
pub(crate) fn action_run(id: &str, outcome: Option<Outcome>) {
    if let Some(action) = Action::parse_catalog(id) {
        let action = ActionRef::Core(CoreAction(action));
        let source = ActionSource::Api;
        record(TelemetryEvent::Action { action, source, outcome, pane_kind: None });
    }
}

/// Writes what was recorded so far, for a process about to end.
pub(super) fn flush() {
    if let Some(recorder) = &poison::lock(&TELEMETRY, "telemetry").recorder
        && !recorder.flush(LAST_WRITE)
    {
        log::info(
            "app.telemetry.not_flushed",
            fields! { "impact" => "the last few things recorded about how the app was used may \
            be missing" },
        );
    }
}

/// Back to recording nothing, for a [`super::reset`].
pub(super) fn forget() {
    set_directory("");
}

/// What the app knows of how Muster is set up. Each daemon records its own plugins and harnesses.
fn setup(config: &Config) -> Setup {
    let shipped = Bindings::default();
    let rebound =
        config.bindings.all().filter(|(action, chord)| *chord != shipped.chord(*action)).count();
    Setup {
        canvas_policy: Some(config.canvas_policy.into()),
        open_urls: Some(config.open_urls.into()),
        theme_custom: Some(config.theme_custom),
        include_count: Some(config.include_count),
        config_schedule_count: Some(count(config.schedules.len())),
        custom_keymap_count: Some(count(rebound + config.bindings.plugins().count())),
        daemon_count: Some(count(config.daemons.len())),
        ..Setup::default()
    }
}

fn count(of: usize) -> u32 {
    u32::try_from(of).unwrap_or(u32::MAX)
}
