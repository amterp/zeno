//! What a daemon records about how Muster is used, and where (`SetTelemetry`).

use std::fs;
use std::io::BufReader;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::persistence::stop;
use crate::support::*;
use muster_core::telemetry::event::{
    ActionRef, ActionSource, CommandRef, ConfigSnapshot, FlagName, MintedPaneId, Outcome,
    SnapshotTrigger,
};
use muster_core::telemetry::{Contents, Role, Skipped, TelemetryEvent, read};
use proto::CoreActionEnding as Ending;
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
        .filter_map(|envelope| match envelope.event {
            TelemetryEvent::ConfigSnapshot(snapshot) => Some(snapshot),
            _ => None,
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

/// Each action recorded: its name, what ran it, and its outcome.
fn actions(daemon: &Daemon) -> Vec<(String, ActionSource, Option<Outcome>)> {
    let events = contents(daemon).events.into_iter();
    events
        .filter_map(|envelope| match envelope.event {
            TelemetryEvent::Action { action, source, outcome, .. } => {
                let name = match action {
                    ActionRef::Core(action) => format!("core.{}", action.0.as_str()),
                    ActionRef::Plugin { plugin, name } => format!("{plugin}.{name}"),
                };
                Some((name, source, outcome))
            }
            _ => None,
        })
        .collect()
}

/// Waits for as many actions as `wanted` names, then checks they are the ones it names.
fn expect_actions(daemon: &Daemon, wanted: &[(&str, ActionSource, Option<Outcome>)]) {
    let wanted: Vec<_> = wanted.iter().map(|(name, s, o)| ((*name).to_string(), *s, *o)).collect();
    until(
        "the actions to be recorded",
        || actions(daemon).len() >= wanted.len(),
        || format!("{wanted:?} wanted, and these are there: {:?}", actions(daemon)),
    );
    assert_eq!(actions(daemon), wanted);
}

const FIXTURE: &str = "name = \"fixture\"\nversion = \"1.0.0\"\napi = \"0.5\"\n";
const FIXTURE_INIT: &str = r#"
muster.action("quick", {}, function() return { text = "done" } end)
muster.action("broken", {}, function() error("no") end)
muster.action("waits", {}, function()
  return { json = muster.exec({"/bin/sh", "-c", "exit 0"}) }
end)
muster.command("greet", {
  summary = "Say hello",
  flags = { whom = { type = "string" }, loud = { type = "bool" } },
  run = function()
    muster.exec({"/bin/sh", "-c", "exit 0"})
    return "hello"
  end,
})
"#;

/// A daemon running the fixture plugin, told to record.
fn recording_with_the_fixture() -> Daemon {
    let files: &[(&str, &str)] = &[("plugin.toml", FIXTURE), ("init.lua", FIXTURE_INIT)];
    let binary = env!("CARGO_BIN_EXE_muster-daemon");
    let daemon = Daemon::start_with_plugins(binary, &[("fixture", files)]);
    expect(&mut daemon.connect(), set(true), proto::Outcome::Done);
    daemon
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

#[test]
fn a_plugins_action_is_recorded_once_when_it_ends_unless_a_window_ran_it() {
    use proto::PluginCaller;

    let daemon = recording_with_the_fixture();
    let mut control = daemon.connect();
    let mut run = |action: &str, caller: PluginCaller| {
        control.ask(session(S::RunPluginAction(proto::RunPluginAction {
            action: action.to_string(),
            caller: caller.into(),
            ..proto::RunPluginAction::default()
        })))
    };
    // The app records these two, since only it knows how the person picked them.
    run("fixture.quick", PluginCaller::Key);
    run("fixture.quick", PluginCaller::Omni);
    run("fixture./Users/someone/notes", PluginCaller::Cli);
    run("fixture.quick", PluginCaller::Cli);
    run("fixture.broken", PluginCaller::Plugin);
    run("fixture.waits", PluginCaller::Api);

    expect_actions(
        &daemon,
        &[
            ("fixture.quick", ActionSource::Api, Some(Outcome::Ok)),
            ("fixture.broken", ActionSource::Plugin, Some(Outcome::Refused)),
            ("fixture.waits", ActionSource::Api, Some(Outcome::Ok)),
        ],
    );
}

#[test]
fn a_programs_core_action_is_recorded_with_what_its_window_said() {
    let daemon = recording();
    make(&mut daemon.connect(), create("acted", in_new_tab("t1")));
    let mut app = crate::core_actions::app(&daemon, true);
    for ending in [Ending::Ran, Ending::Refused, Ending::Unanswered] {
        let program = crate::core_actions::asking(&daemon, "core.zoom", Some("acted"));
        let ask = crate::core_actions::handed(&mut app);
        crate::core_actions::answer(&mut app, ask.asked, ending, "", "");
        program.join().unwrap();
    }
    expect_actions(
        &daemon,
        &[
            ("core.zoom", ActionSource::Api, Some(Outcome::Ok)),
            ("core.zoom", ActionSource::Api, Some(Outcome::Refused)),
            ("core.zoom", ActionSource::Api, None),
        ],
    );
}

#[test]
fn a_plugins_command_is_recorded_by_its_declared_names_and_only_for_the_command_line() {
    const PANE: &str = "p1w3r07bsd";
    let daemon = recording_with_the_fixture();
    let mut control = daemon.connect();
    make(&mut control, create(PANE, in_new_tab("t1")));
    let mut run = |words: &[&str], pane: Option<&str>| {
        control.ask(session(S::RunPluginCommand(proto::RunPluginCommand {
            argv: words.iter().map(ToString::to_string).collect(),
            cwd: "/".to_string(),
            pane: pane.map(String::from),
            json: false,
        })))
    };
    run(&["hunter2"], None);
    run(&["greet", "--whom=hunter2", "--loud"], Some(PANE));
    run(&["greet", "--hunter2"], Some("p2zzzzzzzz"));
    run(&["greet", "--loud", "--whom"], None);

    let commands = until_some("the commands to be recorded", || {
        let events = contents(&daemon).events.into_iter().map(|envelope| envelope.event);
        let held: Vec<_> =
            events.filter(|event| matches!(event, TelemetryEvent::CliCommand { .. })).collect();
        (held.len() >= 3).then_some(held)
    });
    let said: Vec<_> = commands
        .iter()
        .map(|event| {
            let TelemetryEvent::CliCommand {
                command,
                flag_names,
                usage_error,
                in_pane,
                pane_id,
                ..
            } = event
            else {
                unreachable!("only commands were kept")
            };
            let CommandRef::Plugin { plugin, command } = command else { panic!("{command:?}") };
            let flags: Vec<_> = flag_names.iter().map(FlagName::as_str).collect();
            let pane = pane_id.as_ref().map(MintedPaneId::as_str);
            (format!("{plugin} {command}"), flags.join(" "), *usage_error, *in_pane, pane)
        })
        .collect();
    let greet = "fixture greet".to_string();
    assert_eq!(
        said,
        [
            (greet.clone(), "loud whom".to_string(), false, true, Some(PANE)),
            (greet.clone(), String::new(), true, true, None),
            (greet, String::new(), true, false, None),
        ]
    );
    let text = fs::read_to_string(file(&daemon).unwrap()).unwrap();
    assert!(!text.contains("hunter2"), "{text}");
}
