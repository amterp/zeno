//! What a daemon records about how Muster is used, and where (`SetTelemetry`).

use std::fs;
use std::io::BufReader;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::persistence::stop;
use crate::support::*;
use muster_core::telemetry::event::{ConfigSnapshot, SnapshotTrigger};
use muster_core::telemetry::{Contents, Role, Skipped, TelemetryEvent, read};
use proto::session_request::{self, Request as S};

fn directory(daemon: &Daemon) -> PathBuf {
    daemon.root().join("daemon.telemetry")
}

/// The one file a daemon has, whichever month the test runs in.
fn file(daemon: &Daemon) -> Option<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(directory(daemon))
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "jsonl"))
        .collect();
    assert!(files.len() < 2, "{files:?}");
    files.pop()
}

fn contents(daemon: &Daemon) -> Contents {
    let Some(path) = file(daemon) else { return Contents::default() };
    read(BufReader::new(fs::File::open(path).unwrap())).unwrap()
}

fn snapshots(daemon: &Daemon) -> Vec<ConfigSnapshot> {
    let events = contents(daemon).events.into_iter();
    events
        .map(|envelope| match envelope.event {
            TelemetryEvent::ConfigSnapshot(snapshot) => snapshot,
            other => panic!("a daemon records only snapshots, and recorded {other:?}"),
        })
        .collect()
}

fn until_snapshots(daemon: &Daemon, wanted: usize) -> Vec<ConfigSnapshot> {
    until_some(&format!("{wanted} snapshots to be recorded"), || {
        let held = snapshots(daemon);
        (held.len() >= wanted).then_some(held)
    })
}

fn set(enabled: bool) -> proto::request::Service {
    let set = proto::SetTelemetry { enabled, retain_days: 30, max_disk_mb: 16 };
    session(S::SetTelemetry(set))
}

/// A daemon that an app has told to record.
fn recording() -> Daemon {
    let daemon = daemon();
    expect(&mut daemon.connect(), set(true), proto::Outcome::Done);
    daemon
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn a_daemon_records_its_setup_beside_its_socket_without_saying_where_that_is() {
    let daemon = recording();
    let snapshot = until_snapshots(&daemon, 1).remove(0);
    assert_eq!(snapshot.trigger, SnapshotTrigger::Launch);
    let named = |names: &[_], wanted: &str| names.iter().any(|name: &String| name == wanted);
    let plugins = snapshot.setup.enabled_plugins.unwrap();
    let plugins: Vec<String> = plugins.iter().map(ToString::to_string).collect();
    assert!(named(&plugins, "compaction"), "{plugins:?}");
    let harnesses = snapshot.setup.configured_harnesses.unwrap();
    let harnesses: Vec<String> = harnesses.iter().map(ToString::to_string).collect();
    assert!(named(&harnesses, "claude"), "{harnesses:?}");
    assert_eq!(snapshot.setup.names_left_out, 0);
    assert_eq!(snapshot.setup.theme_custom, None, "the daemon does not know the app's theme");

    let contents = contents(&daemon);
    assert_eq!(contents.header.unwrap().role, Role::Daemon);
    assert_eq!(contents.skipped, Skipped::default());
    let file = file(&daemon).unwrap();
    assert_eq!((mode(&directory(&daemon)), mode(&file)), (0o700, 0o600));
    let text = fs::read_to_string(&file).unwrap();
    assert!(!text.contains(&*daemon.root().to_string_lossy()), "{text}");
}

#[test]
fn turning_recording_off_stops_it_and_outlives_a_restart() {
    let mut daemon = recording();
    let mut control = daemon.connect();
    until_snapshots(&daemon, 1);
    let disabled = directory(&daemon).join("disabled");
    assert!(!disabled.exists());

    expect(&mut control, set(false), proto::Outcome::Done);
    expect(&mut control, set(false), proto::Outcome::AlreadySo);
    until("the directory to say recording is off", || disabled.exists(), ());
    let recorded = snapshots(&daemon).len();

    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    assert!(disabled.exists(), "a daemon with no app to tell it keeps the answer");
    expect(&mut control, set(true), proto::Outcome::Done);
    until("the directory to stop saying recording is off", || !disabled.exists(), ());
    let held = until_snapshots(&daemon, recorded + 1);
    assert_eq!(held.len(), recorded + 1, "nothing was recorded while recording was off");
}

/// The config file may say not to record, and only an app can read it.
#[test]
fn a_daemon_no_app_has_told_to_record_records_nothing() {
    let daemon = daemon();
    let disabled = directory(&daemon).join("disabled");
    until("the directory to say recording is off", || disabled.exists(), ());
    // Plugins and harnesses have loaded by the time one can be turned off, which a daemon that
    // records would record.
    let disable =
        session_request::DisablePlugin { name: "compaction".to_string(), all_user: false };
    let mut control = daemon.connect();
    expect(&mut control, session(S::DisablePlugin(disable)), proto::Outcome::Done);
    assert_eq!(file(&daemon), None);

    expect(&mut control, set(true), proto::Outcome::Done);
    assert_eq!(until_snapshots(&daemon, 1)[0].trigger, SnapshotTrigger::Launch);
    assert!(!disabled.exists());
}

#[test]
fn a_limit_of_nothing_is_refused() {
    let daemon = daemon();
    let mut control = daemon.connect();
    for (retain_days, max_disk_mb) in [(0, 16), (30, 0)] {
        let set = proto::SetTelemetry { enabled: true, retain_days, max_disk_mb };
        expect(&mut control, session(S::SetTelemetry(set)), proto::Outcome::Refused);
    }
}

#[test]
fn a_plugin_turned_off_is_one_more_snapshot() {
    let daemon = recording();
    let mut control = daemon.connect();
    until_snapshots(&daemon, 1);
    let name = "compaction".to_string();
    let disable = session_request::DisablePlugin { name, all_user: false };
    for _ in 0..2 {
        expect(&mut control, session(S::DisablePlugin(disable.clone())), proto::Outcome::Done);
    }
    let held = until_snapshots(&daemon, 2);
    assert_eq!(held.len(), 2);
    assert_eq!(held[1].trigger, SnapshotTrigger::Reload);
    let disabled = held[1].setup.disabled_plugins.as_ref().unwrap();
    assert!(disabled.iter().any(|plugin| plugin.as_str() == "compaction"), "{disabled:?}");
}

#[test]
fn a_daemon_taking_over_goes_on_with_the_same_file() {
    let mut daemon = recording();
    until_snapshots(&daemon, 1);
    let before = contents(&daemon).header.unwrap().file_id;
    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{answer:?}");
    until_snapshots(&daemon, 2);
    let contents = contents(&daemon);
    assert_eq!(contents.header.unwrap().file_id, before);
    assert_eq!(contents.skipped, Skipped::default());
}
