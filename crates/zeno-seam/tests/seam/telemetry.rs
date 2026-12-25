//! What the app records about how Zeno is used, and when (`Startup.telemetry_dir`).

use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use prost::Message;
use zeno::proto::{
    ActionUsed, OpenWindow, Quitting, ReloadConfig, Request, Response, RunAction, SearchOmniBar,
    Startup, omni_bar_item, request, response,
};
use zeno::testing::assert_ok;
use zeno_core::telemetry::event::{
    ActionRef, ActionSource, ConfigSnapshot, ErrorCode, Outcome, Setup, SnapshotTrigger, Subsystem,
};
use zeno_core::telemetry::{DISABLED, Role, TelemetryEvent, read};
use zeno_harness::{Daemon, until};

/// A directory of this test's own, holding a config file and where the app records.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let root =
            std::env::temp_dir().join(format!("zeno-telemetry-{name}-{}", std::process::id()));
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
        assert_ok(&answer(request::Payload::ReloadConfig(ReloadConfig::default())));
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
    let reply = zeno::dispatch(&Request::new(payload).encode_to_vec());
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}

/// Everything the app recorded, the last of which a quit waits for.
fn events(directory: &Path) -> Vec<TelemetryEvent> {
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
        .map(|envelope| envelope.event)
        .collect()
}

fn recorded(directory: &Path) -> Vec<ConfigSnapshot> {
    events(directory)
        .into_iter()
        .filter_map(|event| match event {
            TelemetryEvent::ConfigSnapshot(snapshot) => Some(snapshot),
            _ => None,
        })
        .collect()
}

/// Each action recorded: its name as the keymap spells it, how it was picked, and its outcome.
fn actions(directory: &Path) -> Vec<(String, ActionSource, Option<Outcome>)> {
    events(directory)
        .into_iter()
        .filter_map(|event| match event {
            TelemetryEvent::Action { action, source, outcome, .. } => {
                let name = match action {
                    ActionRef::Core(action) => action.0.as_str().to_string(),
                    ActionRef::Plugin { plugin, name } => format!("{plugin}.{name}"),
                };
                Some((name, source, outcome))
            }
            _ => None,
        })
        .collect()
}

fn until_actions(scratch: &Scratch, wanted: &[(&str, ActionSource, Option<Outcome>)]) {
    let wanted: Vec<_> = wanted.iter().map(|(name, s, o)| ((*name).to_string(), *s, *o)).collect();
    let directory = scratch.directory();
    until(
        "the actions to be recorded",
        || actions(&directory).len() >= wanted.len(),
        || format!("{wanted:?} wanted, and these are there: {:?}", actions(&directory)),
    );
    assert_eq!(actions(&directory), wanted);
}

fn used(action: &str, source: zeno::proto::ActionSource) -> request::Payload {
    request::Payload::ActionUsed(ActionUsed { action: action.into(), source: source.into() })
}

fn from_socket(payload: request::Payload) -> Response {
    let reply = zeno::dispatch_from_socket(&Request::new(payload).encode_to_vec());
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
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
    let _turn = zeno::testing::fresh_session();
    let scratch = Scratch::new("nowhere");
    scratch.write("");
    start(&scratch.config().to_string_lossy(), "");
    assert!(recorded(&scratch.directory()).is_empty());
    let left: Vec<_> = fs::read_dir(&scratch.0).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left, ["config.toml"]);
}

#[test]
fn a_launch_with_no_config_file_records_the_defaults() {
    let _turn = zeno::testing::fresh_session();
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
    let _turn = zeno::testing::fresh_session();
    let scratch = Scratch::new("reload");
    scratch.start("[keymap]\ncore.zoom = \"cmd+shift+z\"\n");
    scratch.reload("[keymap]\ncore.zoom = \"cmd+shift+z\"\n");
    scratch.reload("resize_step = \"3c\"\n[keymap]\ncore.zoom = \"cmd+shift+z\"\n");
    scratch.reload(
        "open_urls = \"deny\"\n[keymap]\ncore.zoom = \"\"\ncore.close_pane = \"\"\n\
         [[schedule]]\nid = \"tidy\"\ncron = \"0 9 * * *\"\ncommand = [\"true\"]\n",
    );

    let snapshots = until_recorded(&scratch, 2);
    let triggers: Vec<_> = snapshots.iter().map(|snapshot| snapshot.trigger).collect();
    assert_eq!(triggers, [SnapshotTrigger::Launch, SnapshotTrigger::Reload]);
    let keymaps: Vec<_> = snapshots.iter().map(|s| s.setup.custom_keymap_count).collect();
    assert_eq!(keymaps, [Some(1), Some(2)]);
    assert_ne!(snapshots[0].setup.open_urls, snapshots[1].setup.open_urls);
    let Setup { enabled_plugins, configured_harnesses, config_schedule_count, .. } =
        snapshots[1].setup.clone();
    assert_eq!((enabled_plugins, configured_harnesses), (None, None));
    assert_eq!(config_schedule_count, Some(1));
}

#[test]
fn an_app_told_to_record_nothing_starts_once_a_save_allows_it() {
    let _turn = zeno::testing::fresh_session();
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
    let _turn = zeno::testing::fresh_session();
    let scratch = Scratch::new("refused");
    scratch.start("resize_step = \"three\"\n[telemetry]\nenabled = false\n");
    assert!(recorded(&scratch.directory()).is_empty());
    assert!(!scratch.directory().exists());

    scratch.reload("");
    assert_eq!(until_recorded(&scratch, 1).len(), 1);
}

#[test]
fn an_action_the_person_picks_is_recorded_with_how_they_picked_it() {
    use zeno::proto::ActionSource as Said;

    let _turn = zeno::testing::fresh_session();
    let scratch = Scratch::new("picked");
    scratch.start("");
    assert_ok(&answer(used("split_right", Said::Chord)));
    assert_ok(&answer(used("new_window", Said::Menu)));
    // As the omni bar names its rows, the second one holding the name a person gave a machine.
    assert_ok(&answer(used("core.zoom", Said::OmniBar)));
    assert_ok(&answer(used("core.split_down@hunter2", Said::OmniBar)));
    // Neither is an action of Zeno's or of any plugin here, so neither name is written down.
    assert_ok(&answer(used("set_pane_color", Said::Menu)));
    assert_ok(&answer(used("fixture.whoami", Said::OmniBar)));
    let refused = from_socket(used("split_down", Said::Chord));
    assert!(matches!(refused.payload, Some(response::Payload::Failure(_))), "{refused:?}");

    until_actions(
        &scratch,
        &[
            ("split_right", ActionSource::Chord, None),
            ("new_window", ActionSource::Menu, None),
            ("zoom", ActionSource::OmniBar, None),
            ("split_down", ActionSource::OmniBar, None),
        ],
    );
}

#[test]
fn a_core_action_a_program_runs_is_recorded_once_with_what_came_of_it() {
    let _turn = zeno::testing::fresh_session();
    let scratch = Scratch::new("program");
    scratch.start("");
    let run = |action: &str| {
        request::Payload::RunAction(RunAction { action: action.into(), ..RunAction::default() })
    };
    assert_ok(&from_socket(run("core.reload_config")));
    from_socket(run("core.new_window"));
    from_socket(run("core./Users/someone/notes"));
    // The shell says it picked this one, so running it records nothing more.
    assert_ok(&answer(run("core.reload_config")));

    until_actions(
        &scratch,
        &[
            ("reload_config", ActionSource::Api, Some(Outcome::Ok)),
            ("new_window", ActionSource::Api, Some(Outcome::Refused)),
        ],
    );
}

#[test]
fn a_plugins_action_is_recorded_by_the_name_its_plugin_registered() {
    let _turn = zeno::testing::fresh_session();
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let scratch = Scratch::new("plugin");
    let manifest = "name = \"fixture\"\nversion = \"1.0.0\"\napi = \"0.3\"\n";
    let init = "zeno.action(\"whoami\", { title = \"Who asked\" }, function() end)";
    let files: &[(&str, &str)] = &[("plugin.toml", manifest), ("init.lua", init)];
    let daemon = Daemon::start_with_plugins(zeno_harness::built_daemon(), &[("fixture", files)]);
    let mut log = crate::workspace::following_log(&daemon);
    start(&daemon.zeno_config().to_string_lossy(), &scratch.directory().to_string_lossy());
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    crate::workspace::until_plugins_pushed(&mut log);
    let offered = || {
        let search = SearchOmniBar { query: ">who".into(), ..SearchOmniBar::default() };
        let found = answer(request::Payload::SearchOmniBar(search));
        matches!(found.payload, Some(response::Payload::OmniBarResults(results))
            if results.items.iter().any(|item| matches!(&item.item,
                Some(omni_bar_item::Item::PluginAction(action)) if action.id == "fixture.whoami")))
    };
    until("the plugin's action to reach the window", offered, String::new);

    assert_ok(&answer(used("fixture.whoami", zeno::proto::ActionSource::OmniBar)));
    until_actions(&scratch, &[("fixture.whoami", ActionSource::OmniBar, None)]);
}

#[test]
fn a_reload_that_is_refused_is_a_failure() {
    let _turn = zeno::testing::fresh_session();
    let scratch = Scratch::new("refused-reload");
    scratch.start("");
    until_recorded(&scratch, 1);
    scratch.reload("resize_step = \"3c\"\n");
    // The whole file refused, then one section of it.
    for text in ["resize_step = [hunter2\n", "[keymap]\ncore.zoom = \"hunter2\"\n"] {
        scratch.write(text);
        answer(request::Payload::ReloadConfig(ReloadConfig::default()));
    }
    fs::remove_file(scratch.config()).unwrap();
    answer(request::Payload::ReloadConfig(ReloadConfig::default()));

    let failures = || {
        let events = events(&scratch.directory()).into_iter();
        events
            .filter_map(|event| match event {
                TelemetryEvent::FeatureError { subsystem, code } => Some((subsystem, code)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    until("each refusal", || failures().len() >= 3, || format!("{:?}", failures()));
    assert_eq!(
        failures(),
        [
            (Subsystem::ConfigReload, ErrorCode::Invalid),
            (Subsystem::ConfigReload, ErrorCode::Invalid),
            (Subsystem::ConfigReload, ErrorCode::Unreadable),
        ]
    );
}
