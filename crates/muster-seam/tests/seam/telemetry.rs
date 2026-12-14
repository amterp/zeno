//! What the app records about how Muster is used, and when (`Startup.telemetry_dir`).

use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use muster::proto::{Quitting, ReloadConfig, Request, Response, Startup, request};
use muster::testing::assert_ok;
use muster_core::telemetry::event::{ConfigSnapshot, Setup, SnapshotTrigger};
use muster_core::telemetry::{DISABLED, Role, TelemetryEvent, read};
use muster_harness::until;
use prost::Message;

/// A directory of this test's own, holding a config file and where the app records.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let root =
            std::env::temp_dir().join(format!("muster-telemetry-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Scratch(root)
    }

    fn config(&self) -> PathBuf {
        self.0.join("config.toml")
    }

    fn directory(&self) -> PathBuf {
        self.0.join("telemetry")
    }

    /// Starts the app on a config file holding `text`.
    fn start(&self, text: &str) {
        self.write(text);
        start(&self.config().to_string_lossy(), &self.directory().to_string_lossy());
    }

    fn write(&self, text: &str) {
        fs::write(self.config(), text).unwrap();
    }

    fn reload(&self, text: &str) {
        self.write(text);
        assert_ok(&answer(request::Payload::ReloadConfig(ReloadConfig {})));
    }

    fn disabled(&self) -> bool {
        self.directory().join(DISABLED).exists()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn start(config: &str, directory: &str) {
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string(),
        telemetry_dir: directory.to_string(),
        ..Startup::default()
    })));
}

fn answer(payload: request::Payload) -> Response {
    let reply = muster::dispatch(&Request::new(payload).encode_to_vec());
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}

/// Every snapshot the app recorded, the last of which a quit waits for.
fn recorded(directory: &Path) -> Vec<ConfigSnapshot> {
    assert_ok(&answer(request::Payload::Quitting(Quitting { close_sessions: false })));
    let Ok(entries) = fs::read_dir(directory) else { return Vec::new() };
    entries
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "jsonl"))
        .flat_map(|path| {
            let contents = read(BufReader::new(fs::File::open(path).unwrap())).unwrap();
            assert_eq!(contents.header.unwrap().role, Role::App);
            contents.events
        })
        .map(|envelope| match envelope.event {
            TelemetryEvent::ConfigSnapshot(snapshot) => snapshot,
            other => panic!("the app records only snapshots, and recorded {other:?}"),
        })
        .collect()
}

fn until_recorded(scratch: &Scratch, wanted: usize) -> Vec<ConfigSnapshot> {
    let directory = scratch.directory();
    until(
        "the snapshots to be recorded",
        || recorded(&directory).len() >= wanted,
        || format!("{wanted} wanted, and these are there: {:?}", recorded(&directory)),
    );
    recorded(&directory)
}

#[test]
fn an_app_told_no_directory_records_nothing() {
    let _turn = muster::testing::fresh_session();
    let scratch = Scratch::new("nowhere");
    scratch.write("");
    start(&scratch.config().to_string_lossy(), "");
    assert!(recorded(&scratch.directory()).is_empty());
    let left: Vec<_> = fs::read_dir(&scratch.0).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left, ["config.toml"]);
}

#[test]
fn a_launch_with_no_config_file_records_the_defaults() {
    let _turn = muster::testing::fresh_session();
    let scratch = Scratch::new("no-config");
    start("", &scratch.directory().to_string_lossy());
    let snapshots = until_recorded(&scratch, 1);
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].trigger, SnapshotTrigger::Launch);
    assert_eq!(snapshots[0].setup.custom_keymap_count, Some(0));
    assert_eq!(snapshots[0].setup.theme_custom, Some(false));
}

/// A setting a snapshot does not hold changes nothing about it, and neither does a save that
/// changes nothing.
#[test]
fn a_reload_is_recorded_only_when_it_changes_the_setup() {
    let _turn = muster::testing::fresh_session();
    let scratch = Scratch::new("reload");
    scratch.start("[keymap]\ncore.zoom = \"cmd+shift+z\"\n");
    scratch.reload("[keymap]\ncore.zoom = \"cmd+shift+z\"\n");
    scratch.reload("resize_step = 3\n[keymap]\ncore.zoom = \"cmd+shift+z\"\n");
    scratch.reload("open_urls = \"deny\"\n[keymap]\ncore.zoom = \"\"\ncore.close_pane = \"\"\n");

    let snapshots = until_recorded(&scratch, 2);
    let triggers: Vec<_> = snapshots.iter().map(|snapshot| snapshot.trigger).collect();
    assert_eq!(triggers, [SnapshotTrigger::Launch, SnapshotTrigger::Reload]);
    let keymaps: Vec<_> = snapshots.iter().map(|s| s.setup.custom_keymap_count).collect();
    assert_eq!(keymaps, [Some(1), Some(2)]);
    assert_ne!(snapshots[0].setup.open_urls, snapshots[1].setup.open_urls);
    let Setup { enabled_plugins, configured_harnesses, config_schedule_count, .. } =
        snapshots[1].setup.clone();
    assert_eq!((enabled_plugins, configured_harnesses, config_schedule_count), (None, None, None));
}

#[test]
fn an_app_told_to_record_nothing_starts_once_a_save_allows_it() {
    let _turn = muster::testing::fresh_session();
    let scratch = Scratch::new("off");
    scratch.start("[telemetry]\nenabled = false\n");
    until("recording to be marked off", || scratch.disabled(), String::new);
    assert!(recorded(&scratch.directory()).is_empty());

    scratch.reload("");
    assert_eq!(until_recorded(&scratch, 1).len(), 1);
    assert!(!scratch.disabled());
}

/// The file may be the one that says to record nothing, so the app waits to have read it.
#[test]
fn a_config_refused_at_launch_records_nothing_until_one_is_read() {
    let _turn = muster::testing::fresh_session();
    let scratch = Scratch::new("refused");
    scratch.start("resize_step = \"three\"\n[telemetry]\nenabled = false\n");
    assert!(recorded(&scratch.directory()).is_empty());
    assert!(!scratch.directory().exists());

    scratch.reload("");
    assert_eq!(until_recorded(&scratch, 1).len(), 1);
}
