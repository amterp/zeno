//! What a daemon records about how Zeno is used, and where (`SetTelemetry`).

use std::fs;
use std::io::BufReader;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::lua_types::{make_of_type, with_types};
use crate::persistence::stop;
use crate::pushed_plugins::pushed;
use crate::support::*;
use proto::CoreActionEnding as Ending;
use proto::pane_request::{self, Request as P};
use proto::session_request::{self, Request as S};
use proto::tab_request;
use serde_json::Value;
use zeno_core::telemetry::event::{
    ActionRef, ActionSource, CommandRef, ConfigSnapshot, ErrorCode, FlagName, MintedPaneId,
    Outcome, PaneEvent, PaneKind, SnapshotTrigger, Subsystem,
};
use zeno_core::telemetry::{
    Contents, Envelope, Files, Role, Skipped, TelemetryEvent, header_of, read,
};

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
zeno.action("quick", {}, function() return { text = "done" } end)
zeno.action("broken", {}, function() error("no") end)
zeno.action("waits", {}, function()
  return { json = zeno.exec({"/bin/sh", "-c", "exit 0"}) }
end)
zeno.action("link", {title = "Inspect", interactive = true}, function(ctx)
  ui.input{title = "Inspect the link"}
  error(ctx.args.match)
end)
zeno.command("greet", {
  summary = "Say hello",
  flags = { whom = { type = "string" }, loud = { type = "bool" } },
  run = function()
    zeno.exec({"/bin/sh", "-c", "exit 0"})
    return "hello"
  end,
})
"#;

/// A daemon running the fixture plugin, told to record.
fn recording_with_the_fixture() -> Daemon {
    let files: &[(&str, &str)] = &[("plugin.toml", FIXTURE), ("init.lua", FIXTURE_INIT)];
    let binary = env!("CARGO_BIN_EXE_zeno-daemon");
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
fn a_link_action_records_its_id_after_a_prompt_and_keeps_match_text_out_of_errors() {
    use proto::plugin_link_click::Match;

    let daemon = recording_with_the_fixture();
    let mut control = daemon.connect();
    let private_text = "private terminal match";
    let asked = control.ask(session(S::RunPluginAction(proto::RunPluginAction {
        action: "fixture.link".into(),
        caller: proto::PluginCaller::Link.into(),
        link: Some(proto::PluginLinkClick {
            pane: "p1".into(),
            daemon: "local".into(),
            matched: Some(Match { text: private_text.as_bytes().to_vec(), captures: Vec::new() }),
        }),
        ..proto::RunPluginAction::default()
    })));
    let Some(proto::answer::Detail::PluginPrompt(prompt)) = asked.answer.detail else {
        panic!("expected the link action's prompt, got {asked:?}");
    };
    assert!(actions(&daemon).is_empty());
    let answered = control.ask(session(S::AnswerPluginPrompt(proto::AnswerPluginPrompt {
        id: prompt.id,
        answer: Some("Inspect".into()),
        ..Default::default()
    })));
    assert!(
        matches!(answered.answer.detail, Some(proto::answer::Detail::PluginActionOutcome(ended))
        if ended.exit == 1 && ended.stderr == "The link action failed.")
    );

    expect_actions(&daemon, &[("fixture.link", ActionSource::Link, Some(Outcome::Refused))]);
    let recorded = fs::read_to_string(file(&daemon).unwrap()).unwrap();
    assert!(!recorded.contains(private_text));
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

const PANE: &str = "p1w3r07bsd";

/// Each event of a pane's life recorded: what happened, to which pane, and of what kind.
fn lives(daemon: &Daemon) -> Vec<(PaneEvent, String, PaneKind)> {
    let events = contents(daemon).events.into_iter();
    events
        .filter_map(|envelope| match envelope.event {
            TelemetryEvent::PaneLifecycle { event, pane_id, pane_kind, .. } => {
                Some((event, pane_id.to_string(), pane_kind))
            }
            _ => None,
        })
        .collect()
}

fn expect_lives(daemon: &Daemon, wanted: &[(PaneEvent, &str, PaneKind)]) {
    let wanted: Vec<_> = wanted.iter().map(|(e, pane, k)| (*e, (*pane).to_string(), *k)).collect();
    until(
        "the panes' events to be recorded",
        || lives(daemon).len() >= wanted.len(),
        || format!("{wanted:?} wanted, and these are there: {:?}", lives(daemon)),
    );
    assert_eq!(lives(daemon), wanted);
}

fn failures(daemon: &Daemon) -> Vec<(Subsystem, ErrorCode)> {
    let events = contents(daemon).events.into_iter();
    events
        .filter_map(|envelope| match envelope.event {
            TelemetryEvent::FeatureError { subsystem, code } => Some((subsystem, code)),
            _ => None,
        })
        .collect()
}

/// Waits for as many failures as `wanted` names, then checks they are the ones it names and that
/// the file says nothing of where anything is.
fn expect_failures(daemon: &Daemon, wanted: &[(Subsystem, ErrorCode)]) {
    until(
        "the failures to be recorded",
        || failures(daemon).len() >= wanted.len(),
        || format!("{wanted:?} wanted, and these are there: {:?}", failures(daemon)),
    );
    assert_eq!(failures(daemon), wanted);
    let text = fs::read_to_string(file(daemon).unwrap()).unwrap();
    assert!(!text.contains(&*daemon.root().to_string_lossy()), "{text}");
}

fn canvas(name: &str, placement: proto::Placement) -> proto::request::Service {
    pane(P::CreateCanvas(pane_request::CreateCanvas {
        pane: name.to_string(),
        placement: Some(placement),
        document: Some(proto::CanvasDocument {
            kind: proto::CanvasKind::Markdown.into(),
            title: "Plan".to_string(),
            body: b"hunter2".to_vec(),
            ..proto::CanvasDocument::default()
        }),
        ..pane_request::CreateCanvas::default()
    }))
}

#[test]
fn what_happens_to_a_pane_is_recorded_once_each() {
    use PaneEvent::{Closed, Created, Hidden, Reopened, Shown, Zoomed};
    use PaneKind::{Canvas, Terminal};

    const CANVAS: &str = "p1w3r07bsf";
    let daemon = recording();
    let mut control = daemon.connect();
    let mut done = |request| {
        expect(&mut control, request, proto::Outcome::Done);
    };
    done(pane(P::Create(create(PANE, in_new_tab("t1")))));
    done(canvas(CANVAS, in_new_tab("t2")));
    done(pane(P::Move(pane_request::Move {
        pane: CANVAS.to_string(),
        placement: Some(beside(PANE, proto::Side::Right)),
    })));
    for zoomed in [true, false] {
        done(pane(P::Zoom(pane_request::Zoom {
            pane: PANE.to_string(),
            zoomed,
            panes: Vec::new(),
        })));
    }
    done(pane(P::Move(pane_request::Move {
        pane: CANVAS.to_string(),
        placement: Some(in_new_tab("t2")),
    })));
    for hidden in [true, false] {
        let set = tab_request::SetHidden { tab: "t2".to_string(), hidden, label: None };
        done(tab(tab_request::Request::SetHidden(set)));
    }
    done(close_request(PANE));
    let reopen = pane_request::Reopen { pane: PANE.to_string(), tab: "t3".to_string() };
    done(pane(P::Reopen(reopen)));

    expect_lives(
        &daemon,
        &[
            (Created, PANE, Terminal),
            (Created, CANVAS, Canvas),
            (Zoomed, PANE, Terminal),
            (Hidden, CANVAS, Canvas),
            (Shown, CANVAS, Canvas),
            (Closed, PANE, Terminal),
            (Reopened, PANE, Terminal),
        ],
    );
}

/// A person names their own types, so the records say only that it was one of those.
#[test]
fn a_pane_is_recorded_with_its_type_by_name_only_when_zeno_ships_it() {
    let source = "return { content = 'rows', draw = function() return { 'hello' } end }";
    let daemon = daemon();
    let mut control = daemon.connect();
    expect(&mut control, set(true), proto::Outcome::Done);
    pushed(&mut control, with_types(&[("swordfish", source)]), &Value::Null);
    expect(&mut control, pane(P::Create(create(PANE, in_new_tab("t1")))), proto::Outcome::Done);
    expect(&mut control, canvas("p1w3r07bsf", in_new_tab("t2")), proto::Outcome::Done);
    make_of_type(&mut control, "p1w3r07bsg", "files.browser");
    make_of_type(&mut control, "p1w3r07bsh", "user.swordfish");
    let types = || -> Vec<String> {
        let events = contents(&daemon).events.into_iter();
        events
            .filter_map(|envelope| match envelope.event {
                TelemetryEvent::PaneLifecycle { event: PaneEvent::Created, pane_type, .. } => {
                    Some(pane_type.map(|name| name.to_string()).unwrap_or_default())
                }
                _ => None,
            })
            .collect()
    };
    until("four panes to be recorded", || types().len() >= 4, ());
    assert_eq!(types(), ["terminal", "canvas", "files.browser", "other"]);
    let text = fs::read_to_string(file(&daemon).unwrap()).unwrap();
    assert!(!text.contains("swordfish"), "{text}");
}

/// The pane comes back under a new daemon, so it was neither closed nor made again.
#[test]
fn a_pane_kept_through_a_handoff_and_a_restart_is_neither_closed_nor_created() {
    let mut daemon = recording();
    let mut control = daemon.connect();
    make(&mut control, create(PANE, in_new_tab("t1")));
    assert_eq!(daemon.replace(None).outcome(), proto::Outcome::Done);
    let mut control = daemon.connect();
    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    crate::persistence::until_restored(&mut control, 1);
    expect(&mut control, close_request(PANE), proto::Outcome::Done);

    let kind = PaneKind::Terminal;
    expect_lives(&daemon, &[(PaneEvent::Created, PANE, kind), (PaneEvent::Closed, PANE, kind)]);
}

#[test]
fn a_canvas_that_cannot_be_saved_or_brought_back_is_a_failure() {
    let mut daemon = recording();
    let mut control = daemon.connect();
    expect(&mut control, canvas(PANE, in_new_tab("t1")), proto::Outcome::Done);
    make(&mut control, create("p1w3r07bsf", in_new_tab("t2")));
    stop(&mut daemon, &mut control);
    let held = daemon.root().join("daemon.sock.canvases").join(PANE);
    fs::write(&held, "not a canvas").unwrap();
    daemon.restart();
    crate::persistence::until_restored(&mut daemon.connect(), 1);
    expect_failures(&daemon, &[(Subsystem::Canvas, ErrorCode::Unreadable)]);

    let daemon = daemon_with(&[("ZENO_DAEMON_CANVAS_FAULT", "fail-before-rename")]);
    let mut control = daemon.connect();
    expect(&mut control, set(true), proto::Outcome::Done);
    expect(&mut control, canvas(PANE, in_new_tab("t1")), proto::Outcome::Done);
    let write = pane_request::WriteCanvas { pane: PANE.to_string(), ..Default::default() };
    let document = proto::CanvasDocument {
        kind: proto::CanvasKind::Markdown.into(),
        title: "Plan".to_string(),
        ..proto::CanvasDocument::default()
    };
    let write = pane_request::WriteCanvas { document: Some(document), ..write };
    expect(&mut control, pane(P::WriteCanvas(write)), proto::Outcome::Refused);
    expect_failures(&daemon, &[(Subsystem::Canvas, ErrorCode::Unwritable)]);
}

#[test]
fn a_schedule_whose_command_fails_is_a_failure_and_one_that_works_is_not() {
    use proto::schedule_request::{self, Ask, add};

    let daemon = recording();
    let mut control = daemon.connect();
    for (id, script) in [("works", "exit 0"), ("fails", "echo hunter2 >&2; exit 3")] {
        let argv = ["sh", "-c", script].map(String::from).to_vec();
        for ask in [
            Ask::Add(schedule_request::Add {
                id: Some(id.to_string()),
                when: Some(add::When::InMs(3_600_000)),
                argv,
                ..schedule_request::Add::default()
            }),
            Ask::Run(schedule_request::Run { id: id.to_string() }),
        ] {
            let request = session(S::Schedule(proto::ScheduleRequest { ask: Some(ask) }));
            expect(&mut control, request, proto::Outcome::Done);
        }
    }
    expect_failures(&daemon, &[(Subsystem::ScheduleRun, ErrorCode::Failed)]);
}

#[test]
fn a_handoff_to_a_program_that_is_no_daemon_is_a_failure() {
    let mut daemon = recording();
    let answer = daemon.replace(Some(Path::new("/usr/bin/false")));
    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{answer:?}");
    expect_failures(&daemon, &[(Subsystem::DaemonHandoff, ErrorCode::Failed)]);
}

/// Changing a setting looks at every plugin again, and the one that failed is still that failure.
#[test]
fn a_plugin_that_cannot_load_is_one_failure_however_often_plugins_are_looked_at() {
    let files: &[(&str, &str)] = &[("plugin.toml", FIXTURE), ("init.lua", "error('hunter2')")];
    let binary = env!("CARGO_BIN_EXE_zeno-daemon");
    let mut daemon = Daemon::start_with_plugins(binary, &[("fixture", files)]);
    let mut control = daemon.connect();
    plugins_settled(&mut control, "fixture");
    expect(&mut control, set(true), proto::Outcome::Done);
    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    let disable = session_request::DisablePlugin { name: String::new(), all_user: true };
    expect(&mut control, session(S::DisablePlugin(disable)), proto::Outcome::Done);
    plugins_settled(&mut control, "fixture");
    make(&mut control, create(PANE, in_new_tab("t1")));
    expect_lives(&daemon, &[(PaneEvent::Created, PANE, PaneKind::Terminal)]);
    stop(&mut daemon, &mut control);
    expect_failures(&daemon, &[(Subsystem::PluginLoad, ErrorCode::Failed)]);
}

/// A file beside the daemon's own, such as the `zeno` commands write, with `events` in it.
fn written_by_commands(daemon: &Daemon, events: u64) -> (String, PathBuf) {
    let files = Files::new(&directory(daemon), Role::Cli);
    let now_ms = u64::try_from(
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis(),
    )
    .unwrap();
    for _ in 0..events {
        let event =
            TelemetryEvent::FeatureError { subsystem: Subsystem::Canvas, code: ErrorCode::Failed };
        files.append(&Envelope::new(now_ms, event)).unwrap();
    }
    let name = pull(&mut daemon.connect(), &[], 0).available_files.pop().unwrap();
    let path = directory(daemon).join(&name);
    (name, path)
}

/// Asks for what follows each cursor: a file's name, an offset and a `file_id`.
fn pull(control: &mut Control, from: &[(&str, u64, &str)], most: u32) -> proto::TelemetryPull {
    let cursors = from
        .iter()
        .map(|(name, offset, file_id)| proto::TelemetryFileCursor {
            name: (*name).to_string(),
            offset: *offset,
            file_id: (*file_id).to_string(),
        })
        .collect();
    let asked = proto::PullTelemetry { cursors, max_bytes: most };
    let answer = control.ask(session(S::PullTelemetry(asked))).answer;
    let Some(proto::answer::Detail::TelemetryPull(pulled)) = answer.detail else {
        panic!("nothing was pulled: {}", answer.reason);
    };
    pulled
}

/// Copies one file through `control`, at most `most` bytes at a time, and how many answers that
/// took.
fn copied(control: &mut Control, name: &str, most: u32) -> (Vec<u8>, usize) {
    let (mut copy, mut file_id, mut answers) = (Vec::new(), String::new(), 0);
    loop {
        let offset = copy.len() as u64;
        let chunk = pull(control, &[(name, offset, &file_id)], most).chunks.remove(0);
        answers += 1;
        assert!(chunk.bytes.len() <= most as usize && chunk.bytes.ends_with(b"\n"));
        copy.extend_from_slice(&chunk.bytes);
        assert_eq!((chunk.next_offset, chunk.reset), (copy.len() as u64, false));
        file_id = chunk.file_id;
        if !chunk.has_more {
            return (copy, answers);
        }
    }
}

#[test]
fn two_apps_each_copy_a_file_exactly_and_the_daemon_keeps_it() {
    let daemon = daemon();
    let (name, path) = written_by_commands(&daemon, 200);
    let whole = fs::read(&path).unwrap();
    let (mut first, mut second) = (daemon.connect(), daemon.connect());
    let (copy, answers) = copied(&mut first, &name, 4096);
    assert!(answers > 2, "{} bytes came in {answers} answers", whole.len());
    assert_eq!(copy, whole);
    assert_eq!(copied(&mut second, &name, 256 * 1024), (whole.clone(), 1));
    assert_eq!(fs::read(&path).unwrap(), whole);
}

#[test]
fn asking_for_no_file_names_the_daemon_and_what_it_holds() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let empty = pull(&mut control, &[], 0);
    assert!(empty.chunks.is_empty() && empty.available_files.is_empty(), "{empty:?}");
    let identity = fs::read_to_string(daemon.socket_path().with_extension("identity")).unwrap();
    assert_eq!(empty.daemon, identity.trim());

    let (name, _) = written_by_commands(&daemon, 1);
    let named = pull(&mut control, &[], 0);
    assert!(named.chunks.is_empty());
    assert_eq!(named.available_files, [name]);
}

#[test]
fn a_line_still_being_written_is_held_back_until_it_ends() {
    let daemon = daemon();
    let (name, path) = written_by_commands(&daemon, 2);
    let whole = fs::read(&path).unwrap();
    fs::write(&path, [&whole[..], b"{\"v\":1,"].concat()).unwrap();
    let mut control = daemon.connect();
    let chunk = pull(&mut control, &[(&name, 0, "")], 4096).chunks.remove(0);
    assert_eq!((&chunk.bytes, chunk.has_more), (&whole, true));
    let at = chunk.next_offset;
    let held = pull(&mut control, &[(&name, at, &chunk.file_id)], 4096).chunks.remove(0);
    assert_eq!((held.bytes.len(), held.next_offset), (0, at));

    fs::write(&path, [&whole[..], b"{\"v\":1,}\n"].concat()).unwrap();
    let ended = pull(&mut control, &[(&name, at, &chunk.file_id)], 4096).chunks.remove(0);
    assert_eq!((&ended.bytes[..], ended.has_more), (&b"{\"v\":1,}\n"[..], false));
}

#[test]
fn a_line_too_long_to_fit_an_answer_is_copied_in_parts() {
    let daemon = daemon();
    let (name, path) = written_by_commands(&daemon, 1);
    let mut whole = fs::read(&path).unwrap();
    whole.extend_from_slice(&[b'x'; 10_000]);
    whole.extend_from_slice(b"\n{}\n");
    fs::write(&path, &whole).unwrap();
    let (mut control, mut copy, mut file_id) = (daemon.connect(), Vec::new(), String::new());
    until(
        "the whole file to be copied",
        || {
            let from = [(&name[..], copy.len() as u64, &file_id[..])];
            let chunk = pull(&mut control, &from, 4096).chunks.remove(0);
            copy.extend_from_slice(&chunk.bytes);
            file_id = chunk.file_id;
            !chunk.has_more
        },
        || "there is always more".to_string(),
    );
    assert_eq!(copy, whole);
}

#[test]
fn a_file_deleted_and_begun_again_is_sent_from_its_start() {
    let daemon = daemon();
    let (name, path) = written_by_commands(&daemon, 5);
    let had = fs::metadata(&path).unwrap().len();
    let before = header_of(&fs::File::open(&path).unwrap()).unwrap().unwrap().file_id;
    fs::remove_file(&path).unwrap();
    // Longer than the copy, so that its size alone would not give it away.
    written_by_commands(&daemon, 9);
    let mut control = daemon.connect();
    let chunk = pull(&mut control, &[(&name, had, &before)], 65_536).chunks.remove(0);
    assert!(chunk.reset && chunk.file_id != before);
    assert_eq!(chunk.bytes, fs::read(&path).unwrap());

    let past = chunk.next_offset + 1;
    let shorter = pull(&mut control, &[(&name, past, &chunk.file_id)], 65_536).chunks.remove(0);
    assert!(shorter.reset, "the same file, cut short under its copy");
}

#[test]
fn only_usage_files_are_handed_out() {
    let daemon = daemon();
    let (name, path) = written_by_commands(&daemon, 1);
    let linked = "app-2026-01.jsonl";
    std::os::unix::fs::symlink(&path, directory(&daemon).join(linked)).unwrap();
    fs::write(directory(&daemon).join("app-2026-02.jsonl"), "no header\n").unwrap();
    let identity = "../daemon.identity";
    assert!(directory(&daemon).join(identity).exists());
    let absent = "cli-2020-01.jsonl";
    let from = [(identity, 0, ""), (linked, 0, ""), ("app-2026-02.jsonl", 0, ""), (absent, 0, "")];
    let pulled = pull(&mut daemon.connect(), &from, 4096);
    assert!(pulled.chunks.is_empty(), "{:?}", pulled.chunks);
    assert_eq!(pulled.available_files, ["app-2026-02.jsonl".to_string(), name]);
}
