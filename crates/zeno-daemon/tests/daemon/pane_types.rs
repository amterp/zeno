//! Panes whose type draws rows (`docs/pane-types.md`): made, read, attached, closed, and brought
//! back by a reopen, a restart and another daemon. `test.row` draws its argument and how many
//! times its code was started, which it keeps in a field. `test.shell` is a shell with keys.

use std::time::Duration;

use proto::Outcome;
use proto::input_event::{self, Input as Event};
use proto::pane_request::{self, Create};
use proto::session_request;
use zeno_harness::{Input, LUA_CANVAS, LUA_TERMINAL, TEST_TYPES, until_some, write_script};

use crate::persistence::{record, state_file, stop, until_restored, until_saved};
use crate::reopen::{close, reopened};
use crate::support::*;

pub(crate) const TYPES: (&str, &str) = (TEST_TYPES, "1");
pub(crate) const FAULT: &str = "ZENO_DAEMON_HANDOFF_FAULT";

pub(crate) fn row(name: &str, placement: proto::Placement, text: &str) -> Create {
    Create {
        r#type: Some("test.row".to_string()),
        args_json: serde_json::json!({ "text": text }).to_string(),
        ..create(name, placement)
    }
}

fn refusal(control: &mut Control, create: Create) -> String {
    expect(control, create_request(create), Outcome::Refused).answer.reason
}

/// Waits until the pane has a title too, which its type sends with its row.
fn until_drawn(control: &mut Control, name: &str, shown: &str) {
    until_text(control, name, shown);
    let title = shown.split(',').next().unwrap();
    let titled = |control: &mut Control| record(&snapshot(control), name).type_title == title;
    until("the pane's title", || titled(control), ());
}

#[test]
fn a_pane_of_a_type_holds_the_rows_its_code_gives() {
    let daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let made = make(&mut control, row("rows", beside("p1", proto::Side::Right), "hello"));
    until_drawn(&mut control, "rows", "hello, opened 1");

    let snapshot = snapshot(&mut control);
    let rows = record(&snapshot, "rows");
    assert!(matches!(rows.kind, Some(proto::pane::Kind::Rows(_))), "{rows:?}");
    let named = |pane: &str| record(&snapshot, pane).r#type.clone().unwrap();
    assert_eq!((named("rows").name, named("rows").source), ("test.row".into(), "local".into()));
    assert_eq!((named("p1").name, named("p1").source), ("terminal".into(), "builtin".into()));
    assert_eq!(rows.directory, "", "no program runs in it");
    let Some(proto::answer::Detail::Created(created)) = made.answer.detail else {
        panic!("{:?}", made.answer);
    };
    assert_eq!(rows.callsign.as_deref(), Some(created.callsign.as_str()));
}

#[test]
fn what_a_type_cannot_be_made_with_is_refused_and_makes_nothing() {
    let daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    let made = |change: &dyn Fn(&mut Create)| {
        let mut create = row("rows", in_new_tab("t1"), "hello");
        change(&mut create);
        create
    };
    let cases: [(&str, Create); 9] = [
        ("test.row", made(&|create| create.r#type = Some("test.gone".into()))),
        ("text", made(&|create| create.args_json = String::new())),
        ("texts", made(&|create| create.args_json = r#"{"text":"a","texts":"b"}"#.into())),
        ("JSON object", made(&|create| create.args_json = "[]".into())),
        ("no command", made(&|create| create.command = Some("top".into()))),
        ("no directory", made(&|create| create.directory = Some("/tmp".into()))),
        (
            "zeno canvas open",
            made(&|create| {
                create.r#type = Some("canvas".into());
                create.args_json = String::new();
            }),
        ),
        ("no pane type", made(&|create| create.r#type = Some("conversation".into()))),
        ("text", made(&|create| create.r#type = Some("terminal".into()))),
    ];
    for (expected, create) in cases {
        let why = refusal(&mut control, create);
        assert!(why.contains(expected), "{expected}: {why}");
    }
    assert!(snapshot(&mut control).panes.is_empty());
}

#[test]
fn the_api_and_lua_make_a_pane_of_a_type() {
    let daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    let asked = |operation: &str, args: &str| api::NewPane {
        operation: operation.into(),
        name: operation.into(),
        r#type: Some("test.row".into()),
        args_json: args.into(),
        ..Default::default()
    };
    let mut client = daemon.api();
    let made = client.ask(new_pane(asked("made", r#"{"text":"from the API"}"#)));
    assert_eq!(made.outcome(), api::Outcome::Done, "{:?}", made.answer);
    let Some(api::answer::Detail::Made(made)) = made.answer.detail else { panic!("{made:?}") };
    until_text(&mut control, &made.pane, "from the API, opened 1");

    let hello = r#"{"text":"hello"}"#;
    let env = [("LEVEL".to_string(), "3".to_string())].into();
    for (wrong, saying) in [
        (asked("bare", ""), "needs `text`"),
        (asked("listed", "[]"), "not a JSON object"),
        (api::NewPane { env, ..asked("env", hello) }, "no environment"),
        (api::NewPane { r#type: Some("no.such".into()), ..asked("gone", hello) }, "no.such"),
        (api::NewPane { r#type: None, ..asked("shell", hello) }, "it takes none"),
    ] {
        let refused = client.ask(new_pane(wrong));
        assert_eq!(refused.outcome(), api::Outcome::Refused, "{saying}");
        assert!(refused.answer.reason.contains(saying), "{saying}: {}", refused.answer.reason);
    }

    let made = crate::workspace::eval(
        &mut control,
        "local r = zeno.pane.new({ type = 'test.row', args = { text = 'from Lua' },
                                   operation = 'lua', await = true })
         return { outcome = r.outcome, pane = r.pane }",
    );
    assert_eq!(made["outcome"], "done", "{made}");
    until_text(&mut control, made["pane"].as_str().unwrap(), "from Lua, opened 1");
    assert_eq!(snapshot(&mut control).panes.len(), 2);
}

#[test]
fn a_test_type_is_not_there_unless_asked_for() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let why = refusal(&mut control, row("rows", in_new_tab("t1"), "hello"));
    assert!(why.contains("this daemon has terminal, canvas"), "{why}");
}

#[test]
fn a_surface_shows_the_rows_and_a_new_size_draws_them_again() {
    let daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    make(&mut control, row("rows", in_new_tab("t1"), "hello"));
    until_text(&mut control, "rows", "hello, opened 1");

    let mut stream = attached(&daemon, "rows", false);
    let mut surface = Surface::new(80, 24);
    surface.follow(&mut stream, "the replay", true, |surface| {
        surface.screen().contains("hello, opened 1")
    });

    stream.resize(proto::Grid { cols: 5, rows: 3, width_px: 50, height_px: 60 });
    until("the pane to take the size", || grid_of(&mut control, "rows").cols == 5, ());
    assert_eq!(only_row(&mut control, "rows"), "hello", "cut, never wrapped");
    stream.resize(proto::Grid { cols: 40, rows: 3, width_px: 400, height_px: 60 });
    until_text(&mut control, "rows", "hello, opened 1");

    close(&mut control, "rows");
    surface.follow(&mut stream, "the pane closing", true, |surface| surface.detached.is_some());
    assert_eq!(surface.detached, Some(proto::DetachReason::Closed));
}

/// The screen of a pane that shows one row, whole.
fn only_row(control: &mut Control, pane: &str) -> String {
    let screen = screen_text(control, pane);
    screen.strip_prefix("its screen:\n").expect("the pane has a screen").trim_end().to_string()
}

fn grid_of(control: &mut Control, pane: &str) -> proto::Grid {
    let answer = expect(control, read_grids_request(), Outcome::Done).answer;
    let Some(proto::answer::Detail::Grids(grids)) = answer.detail else { panic!("{answer:?}") };
    grids.panes[pane]
}

#[test]
fn code_that_fails_says_why_in_its_pane_until_it_draws() {
    let daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    make(&mut control, row("rows", in_new_tab("t1"), "broken"));
    until_text(&mut control, "rows", "Broken on purpose.");

    let mut stream = attached(&daemon, "rows", false);
    stream.resize(proto::Grid { cols: 40, rows: 3, width_px: 400, height_px: 60 });
    until_text(&mut control, "rows", "broken, opened 1");
    assert_eq!(only_row(&mut control, "rows"), "broken, opened 1");
}

#[test]
fn nothing_is_typed_at_rows() {
    let daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    make(&mut control, row("rows", in_new_tab("t1"), "hello"));
    until_text(&mut control, "rows", "hello, opened 1");
    let capture = pane_request::Request::Capture(pane_request::Capture {
        pane: "rows".into(),
        ..Default::default()
    });
    let refused = expect(&mut control, pane(capture), Outcome::Refused).answer.reason;
    assert!(refused.contains("no program runs in it"), "{refused}");
}

#[test]
fn a_reopened_pane_gives_its_type_what_it_saved() {
    let daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, row("rows", beside("p1", proto::Side::Right), "hello"));
    until_text(&mut control, "rows", "hello, opened 1");
    close(&mut control, "rows");
    let back = reopened(&mut control, "rows", "t2");
    assert_eq!((back.tab.as_str(), back.made_tab), ("t1", false));
    until_drawn(&mut control, "rows", "hello, opened 2");
}

#[test]
fn a_restarted_daemon_gives_a_type_what_it_saved() {
    let mut daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    make(&mut control, row("rows", in_new_tab("t1"), "hello"));
    until_text(&mut control, "rows", "hello, opened 1");
    let before = record(&snapshot(&mut control), "rows").clone();
    stop(&mut daemon, &mut control);
    daemon.restart();

    let mut control = daemon.connect();
    until_restored(&mut control, 1);
    until_drawn(&mut control, "rows", "hello, opened 2");
    let after = record(&snapshot(&mut control), "rows").clone();
    assert_eq!((after.r#type, after.callsign), (before.r#type, before.callsign));
}

#[test]
fn a_pane_whose_type_is_gone_says_so_and_keeps_what_it_saved() {
    let mut daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    make(&mut control, row("rows", in_new_tab("t1"), "hello"));
    until_text(&mut control, "rows", "hello, opened 1");
    stop(&mut daemon, &mut control);

    daemon.set_environment(TYPES.0, None);
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 1);
    until_text(&mut control, "rows", "No plugin provides the pane type test.row.");
    assert_eq!(record(&snapshot(&mut control), "rows").type_title, "hello");
    make(&mut control, create("p1", in_new_tab("t2")));
    until_saved(&daemon, "\"p1\"");
    stop(&mut daemon, &mut control);

    daemon.set_environment(TYPES.0, Some(TYPES.1));
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 2);
    until_text(&mut control, "rows", "hello, opened 2");
}

/// An older daemon started on the file later refuses a format it does not know, and with it every
/// pane, so the new one is used only while something needs it.
#[test]
fn the_state_file_takes_the_new_format_only_while_a_type_needs_it() {
    let daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    let version = |daemon: &Daemon| {
        let written = std::fs::read(state_file(daemon)).ok()?;
        serde_json::from_slice::<serde_json::Value>(&written).ok()?["version"].as_u64()
    };
    make(&mut control, create("p1", in_new_tab("t1")));
    until_saved(&daemon, "\"p1\"");
    assert_eq!(version(&daemon), Some(1));

    make(&mut control, row("rows", beside("p1", proto::Side::Right), "hello"));
    until("the new format", || version(&daemon) == Some(11), ());
    crate::reopen::set_reopen_closed(&mut control, 0);
    close(&mut control, "rows");
    until("the old format", || version(&daemon) == Some(1), ());
}

/// The same once the time to reopen its last pane of a type is over, with nothing else changing.
#[test]
fn the_state_file_leaves_the_new_format_when_a_closed_pane_can_no_longer_be_reopened() {
    let daemon = Daemon::start_held_with(&[TYPES]);
    let mut control = daemon.connect();
    let saved = || -> Option<serde_json::Value> {
        serde_json::from_slice(&std::fs::read(state_file(&daemon)).ok()?).ok()
    };
    let version = || saved()?["version"].as_u64();
    // With no shell open, whose own changes would have the file written again.
    make(&mut control, row("rows", in_new_tab("t1"), "hello"));
    crate::reopen::set_reopen_closed(&mut control, 10);
    close(&mut control, "rows");
    daemon.advance(Duration::from_secs(5));
    until(
        "the closed pane in the file",
        || {
            saved().is_some_and(|saved| {
                saved["closed_panes"].as_array().is_some_and(|closed| closed.len() == 1)
            })
        },
        (),
    );
    assert_eq!(version(), Some(11));

    daemon.advance(Duration::from_mins(11));
    until("the old format", || version() == Some(1), ());
}

#[test]
fn another_daemon_taking_over_starts_the_type_with_what_it_saved() {
    let mut daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, row("rows", beside("p1", proto::Side::Right), "hello"));
    until_drawn(&mut control, "rows", "hello, opened 1");
    let mut stream = attached(&daemon, "rows", false);
    let mut surface = Surface::new(80, 24);
    surface.follow(&mut stream, "the replay", true, |surface| surface.replays > 0);
    let before = snapshot(&mut control);

    let replaced = daemon.replace(None);
    assert_eq!(replaced.outcome(), Outcome::Done, "{replaced:?}");
    surface.follow(&mut stream, "the detach", true, |surface| surface.detached.is_some());
    assert_eq!(surface.detached, Some(proto::DetachReason::Replaced));

    let mut control = daemon.connect();
    until_drawn(&mut control, "rows", "hello, opened 2");
    let after = snapshot(&mut control);
    assert_eq!(after.tabs, before.tabs);
    let order = |snapshot: &proto::Snapshot| -> Vec<String> {
        snapshot.panes.iter().map(|pane| pane.pane.clone()).collect()
    };
    assert_eq!(order(&after), order(&before));
    assert_eq!(record(&after, "rows").r#type, record(&before, "rows").r#type);
}

#[test]
fn a_daemon_from_before_types_is_not_handed_a_pane_it_cannot_hold() {
    let mut daemon = daemon_with(&[TYPES, (FAULT, "accept-1.31")]);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, row("rows", beside("p1", proto::Side::Right), "hello"));
    until_text(&mut control, "rows", "hello, opened 1");
    let pid = daemon.pid();
    for state in ["live", "remembered"] {
        let refused = daemon.replace(None);
        assert_eq!(refused.outcome(), Outcome::Refused, "{state}: {refused:?}");
        for said in ["rows", "protocol 1.32", "1.31"] {
            assert!(refused.reason.contains(said), "{state}: {said}: {}", refused.reason);
        }
        assert_eq!(daemon.pid(), pid);
        if state == "live" {
            // Refused before the types were stopped, so none was started again.
            until_text(&mut control, "rows", "hello, opened 1");
            close(&mut control, "rows");
        }
    }
    reopened(&mut control, "rows", "t2");
    crate::reopen::set_reopen_closed(&mut control, 0);
    close(&mut control, "rows");
    let replaced = daemon.replace(None);
    assert_eq!(replaced.outcome(), Outcome::Done, "with no such pane left: {replaced:?}");
}

/// Until the new daemon serves, the old one may take its panes back, and code that had run in both
/// would have done whatever it does twice.
#[test]
fn a_daemon_that_dies_before_it_serves_has_started_no_type() {
    let mut daemon = daemon_with(&[TYPES, (FAULT, "exit-after-commit")]);
    let mut control = daemon.connect();
    make(&mut control, row("rows", in_new_tab("t1"), "hello"));
    until_text(&mut control, "rows", "hello, opened 1");
    let refused = daemon.replace(None);
    assert_eq!(refused.outcome(), Outcome::Refused, "{refused:?}");
    until_text(&mut control, "rows", "hello, opened 2");

    let started = |pid| {
        let logged = crate::plugins::logged_by(&daemon, pid);
        let is_start = |event| matches!(event, "daemon.type.started" | "daemon.type.restarted");
        logged.iter().filter(|record| record["event"].as_str().is_some_and(is_start)).count()
    };
    assert_eq!((started(Some(daemon.pid().cast_signed())), started(None)), (2, 2));
}

#[test]
fn a_handoff_that_fails_starts_the_types_again() {
    let mut daemon = daemon_with(&[TYPES, (FAULT, "exit-before-ready")]);
    let mut control = daemon.connect();
    make(&mut control, row("rows", in_new_tab("t1"), "hello"));
    until_text(&mut control, "rows", "hello, opened 1");
    let refused = daemon.replace(None);
    assert_eq!(refused.outcome(), Outcome::Refused, "{refused:?}");
    until_text(&mut control, "rows", "hello, opened 2");
}

const COUNT: &str = "cmd+j";
const FAIL: &str = "cmd+shift+f";
const HANG: &str = "cmd+shift+h";

/// A pane of a type on a shell, whose program writes every byte it is sent to a file.
pub(crate) struct Listening {
    pub(crate) control: Control,
    input: Input,
    heard: std::path::PathBuf,
}

impl Listening {
    fn made(daemon: &Daemon, text: &str) -> Listening {
        Listening::of_type(daemon, "test.shell", &serde_json::json!({ "text": text }))
    }

    pub(crate) fn of_type(daemon: &Daemon, r#type: &str, args: &serde_json::Value) -> Listening {
        let mut control = daemon.connect();
        let heard = daemon.root().join("heard");
        let command = format!("stty raw -echo; echo ready; exec cat > {}", heard.display());
        let made = Create {
            r#type: Some(r#type.to_string()),
            args_json: args.to_string(),
            command: Some(command),
            ..create("keys", in_new_tab("t1"))
        };
        make(&mut control, made);
        until_text(&mut control, "keys", "ready");
        Listening { control, input: Input::connect(daemon.socket_path()), heard }
    }

    /// Speaks to the daemon that serves now.
    pub(crate) fn reconnect(&mut self, daemon: &Daemon) {
        self.control = daemon.connect();
        self.input = Input::connect(daemon.socket_path());
    }

    pub(crate) fn take(&mut self, chord: &str) {
        self.input.send("keys", Event::TypeKey(input_event::TypeKey { chord: chord.to_string() }));
    }

    pub(crate) fn press(&mut self, letter: char, action: proto::KeyAction) {
        let key = input_event::Key {
            action: action.into(),
            text: letter.to_string(),
            unshifted_codepoint: u32::from(letter),
            ..input_event::Key::default()
        };
        self.input.send("keys", Event::Key(key));
    }

    pub(crate) fn until_heard(&self, bytes: &[u8]) {
        let heard = || bytes_in(&self.heard);
        until("the program to hear it", || heard() == bytes, || format!("{:?}", heard()));
    }

    pub(crate) fn until_says(&mut self, text: &str, fault: bool) {
        until_says(&mut self.control, Some((text, fault)));
    }
}

pub(crate) fn until_says(control: &mut Control, expected: Option<(&str, bool)>) {
    let expected =
        expected.map(|(text, fault)| proto::TypeNotice { text: text.to_string(), fault });
    until(
        &format!("the header to say {expected:?}"),
        || record(&snapshot(control), "keys").type_notice == expected,
        (),
    );
}

pub(crate) fn keys_of(control: &mut Control) -> Vec<String> {
    record(&snapshot(control), "keys").type_keys.clone()
}

#[test]
fn a_pane_is_announced_with_its_types_keys_and_code() {
    let daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    expect(&mut control, subscribe_request(), Outcome::Done);
    for (tab, name) in [("t1", "test.shell"), ("t2", "test.row")] {
        let pane = name.rsplit('.').next().unwrap();
        let asked = Create {
            r#type: Some(name.to_string()),
            args_json: serde_json::json!({ "text": "" }).to_string(),
            ..create(pane, in_new_tab(tab))
        };
        let events = make(&mut control, asked).events;
        let opened: Vec<_> = events
            .iter()
            .filter_map(|event| match &event.event {
                Some(proto::event::Event::PaneOpened(opened)) => opened.pane.as_ref(),
                _ => None,
            })
            .collect();
        let [opened] = opened[..] else { panic!("{events:?}") };
        assert!(opened.type_restarts, "{opened:?}");
        assert_eq!(opened.type_keys.is_empty(), name == "test.row", "{opened:?}");
    }
}

#[test]
fn a_declared_key_reaches_the_type_and_never_its_shell() {
    let daemon = daemon_with(&[TYPES]);
    let mut pane = Listening::made(&daemon, "");
    assert_eq!(keys_of(&mut pane.control), [COUNT, FAIL, HANG]);
    pane.take(COUNT);
    pane.until_says("pressed 1, opened 1", false);
    pane.take(COUNT);
    pane.until_says("pressed 2, opened 1", false);

    pane.press('a', proto::KeyAction::Release);
    pane.until_says("pressed 2, opened 1", false);
    pane.press('b', proto::KeyAction::Press);
    until_says(&mut pane.control, None);
    pane.until_heard(b"b");
}

#[test]
fn a_binding_that_types_takes_the_types_notice_away() {
    let daemon = daemon_with(&[TYPES]);
    let mut pane = Listening::made(&daemon, "");
    pane.take(COUNT);
    pane.until_says("pressed 1, opened 1", false);
    let bound = input_event::perform::Action::Raw(b"\x1b[15~".to_vec());
    let bound = input_event::Perform { action: Some(bound), ..Default::default() };
    pane.input.send("keys", Event::Perform(bound));
    pane.until_heard(b"\x1b[15~");
    until_says(&mut pane.control, None);
}

#[test]
fn a_shell_pane_declares_no_keys_and_takes_none() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("keys", in_new_tab("t1")));
    assert!(keys_of(&mut control).is_empty());
    let mut input = Input::connect(daemon.socket_path());
    input.send("keys", Event::TypeKey(input_event::TypeKey { chord: COUNT.to_string() }));
    crate::handoff::type_line(&mut input, "keys", "echo still $((40 + 2))");
    until_text(&mut control, "keys", "still 42");
}

#[test]
fn a_type_that_fails_says_so_and_keeps_its_keys_from_the_shell() {
    let daemon = daemon_with(&[TYPES]);
    let mut pane = Listening::made(&daemon, "");
    pane.take(FAIL);
    pane.until_says("Failed on purpose.", true);
    assert_eq!(keys_of(&mut pane.control), [COUNT, FAIL, HANG]);

    pane.take(COUNT);
    pane.until_says("pressed 1, opened 1", false);
    pane.press('b', proto::KeyAction::Press);
    pane.until_says("Failed on purpose.", true);
    pane.until_heard(b"b");
}

#[test]
fn a_type_that_is_stuck_does_not_hold_up_what_is_typed() {
    let daemon = daemon_with(&[TYPES]);
    let mut pane = Listening::made(&daemon, "");
    pane.take(HANG);
    pane.take(COUNT);
    pane.press('b', proto::KeyAction::Press);
    pane.until_heard(b"b");
    assert_eq!(record(&snapshot(&mut pane.control), "keys").type_notice, None);
}

#[test]
fn a_reopened_shell_keeps_its_types_keys_and_fields() {
    let daemon = daemon_with(&[TYPES]);
    let mut pane = Listening::made(&daemon, "");
    pane.take(COUNT);
    pane.until_says("pressed 1, opened 1", false);
    close(&mut pane.control, "keys");
    reopened(&mut pane.control, "keys", "t2");
    assert_eq!(keys_of(&mut pane.control), [COUNT, FAIL, HANG]);
    pane.take(COUNT);
    pane.until_says("pressed 2, opened 2", false);
}

#[test]
fn a_shell_whose_type_is_gone_gives_its_keys_back_and_says_why() {
    let mut daemon = daemon_with(&[TYPES]);
    let mut pane = Listening::made(&daemon, "");
    pane.take(COUNT);
    pane.until_says("pressed 1, opened 1", false);
    stop(&mut daemon, &mut pane.control);

    daemon.set_environment(TYPES.0, None);
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 1);
    until_says(&mut control, Some(("No plugin provides the pane type test.shell.", true)));
    assert!(keys_of(&mut control).is_empty());
    assert!(!record(&snapshot(&mut control), "keys").type_restarts);
    stop(&mut daemon, &mut control);

    daemon.set_environment(TYPES.0, Some(TYPES.1));
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 1);
    until_says(&mut control, None);
    assert_eq!(keys_of(&mut control), [COUNT, FAIL, HANG]);
    assert!(record(&snapshot(&mut control), "keys").type_restarts);
}

#[test]
fn another_daemon_taking_over_a_shell_keeps_its_types_keys_and_program() {
    let mut daemon = daemon_with(&[TYPES]);
    let mut pane = Listening::made(&daemon, "");
    pane.take(FAIL);
    pane.until_says("Failed on purpose.", true);
    pane.press('a', proto::KeyAction::Press);
    pane.until_heard(b"a");

    let replaced = daemon.replace(None);
    assert_eq!(replaced.outcome(), Outcome::Done, "{replaced:?}");
    pane.reconnect(&daemon);
    until_says(&mut pane.control, None);
    assert_eq!(keys_of(&mut pane.control), [COUNT, FAIL, HANG]);
    pane.take(COUNT);
    pane.until_says("pressed 1, opened 2", false);
    pane.press('b', proto::KeyAction::Press);
    pane.until_heard(b"ab");
}

/// A key of the type's pressed once its code has stopped for a handoff waits for the daemon that
/// starts it next, whichever that is.
#[test]
fn a_types_key_pressed_during_a_handoff_is_told_once() {
    for (faults, outcome) in [
        ("pause-before-hold", Outcome::Done),
        ("pause-before-ready", Outcome::Done),
        ("pause-before-hold,exit-before-ready", Outcome::Refused),
        ("pause-before-ready,exit-before-ready", Outcome::Refused),
    ] {
        let mut daemon = daemon_with(&[TYPES, (FAULT, faults)]);
        let mut pane = Listening::made(&daemon, "");
        let replacing = daemon.start_replacing(None);
        daemon.paused();
        pane.take(COUNT);
        pane.press('a', proto::KeyAction::Press);
        pane.until_heard(b"a");
        daemon.resume();
        let answer = daemon.finish_replacing(replacing);
        assert_eq!(answer.outcome(), outcome, "{faults}: {}", answer.reason);

        pane.reconnect(&daemon);
        pane.until_says("pressed 1, opened 2", false);
        pane.take(COUNT);
        pane.until_says("pressed 2, opened 2", false);
    }
}

/// Return restarts a broken type, and may have been pressed just before the handoff stopped them.
#[test]
fn a_type_restarted_as_a_handoff_stops_it_does_not_run_in_the_old_daemon() {
    let mut daemon = daemon_with(&[TYPES, (FAULT, "pause-before-hold,restart-before-settle")]);
    let mut pane = Listening::made(&daemon, "");
    let replacing = daemon.start_replacing(None);
    daemon.paused();
    pane.take(COUNT);
    pane.press('a', proto::KeyAction::Press);
    pane.until_heard(b"a");
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), Outcome::Done, "{}", answer.reason);

    pane.reconnect(&daemon);
    pane.until_says("pressed 1, opened 2", false);
}

/// The daemon handing over is sent keys until it is gone, and until then the new one can neither
/// hand over in turn nor end the run they were pressed for.
#[test]
fn a_types_key_sent_to_a_daemon_on_its_way_out_reaches_the_one_that_serves() {
    let mut daemon = daemon_with(&[TYPES, (FAULT, "pause-after-serving")]);
    let mut pane = Listening::made(&daemon, "");
    let replacing = daemon.start_replacing(None);
    daemon.paused();
    pane.take(COUNT);
    let next = session_request::Replace::default();
    let again = session(session_request::Request::Replace(next));
    let refused = expect(&mut daemon.connect(), again, Outcome::Refused).answer.reason;
    assert!(refused.contains("ask again"), "{refused}");
    let refused = restart_type(&mut daemon.connect(), "keys", true, Outcome::Refused);
    assert!(refused.contains("ask again"), "{refused}");
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), Outcome::Done, "{}", answer.reason);

    pane.control = daemon.connect();
    pane.until_says("pressed 1, opened 2", false);
    let replacing = daemon.start_replacing(None);
    daemon.paused();
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), Outcome::Done, "{}", answer.reason);
}

/// The daemon taking over may still die and give the panes back, so its types are told none of the
/// keys that the other would then tell its own.
#[test]
fn a_types_key_is_not_told_twice_when_the_new_daemon_dies_after_it_starts() {
    let faults = "pause-before-hold,pause-before-serving,exit-after-commit";
    let mut daemon = daemon_with(&[TYPES, (FAULT, faults)]);
    let mut pane = Listening::made(&daemon, "");
    let replacing = daemon.start_replacing(None);
    daemon.paused();
    pane.take(FAIL);
    pane.press('a', proto::KeyAction::Press);
    pane.until_heard(b"a");
    daemon.resume();
    daemon.paused();
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), Outcome::Refused, "{}", answer.reason);

    pane.control = daemon.connect();
    pane.until_says("Failed on purpose.", true);
    let log = written(&daemon.root().join("daemon.log"));
    assert_eq!(log.matches("daemon.type.failed").count(), 1, "{log}");
}

pub(crate) fn restart_type(
    control: &mut Control,
    name: &str,
    start_over: bool,
    outcome: Outcome,
) -> String {
    let restart = pane_request::RestartType { pane: name.to_string(), start_over };
    expect(control, pane(pane_request::Request::RestartType(restart)), outcome).answer.reason
}

#[test]
fn a_restarted_type_keeps_what_it_saved_and_its_program() {
    let daemon = daemon_with(&[TYPES]);
    let mut pane = Listening::made(&daemon, "");
    pane.take(COUNT);
    pane.until_says("pressed 1, opened 1", false);
    pane.take(FAIL);
    pane.until_says("Failed on purpose.", true);

    restart_type(&mut pane.control, "keys", false, Outcome::Done);
    until_says(&mut pane.control, None);
    pane.take(COUNT);
    pane.until_says("pressed 2, opened 2", false);

    restart_type(&mut pane.control, "keys", true, Outcome::Done);
    pane.take(COUNT);
    pane.until_says("pressed 1, opened 1", false);
    pane.press('b', proto::KeyAction::Press);
    pane.until_heard(b"b");
}

#[test]
fn the_log_tells_a_types_start_its_restart_and_its_stop_apart() {
    let daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    make(&mut control, row("rows", in_new_tab("t1"), "hello"));
    until_text(&mut control, "rows", "hello, opened 1");
    restart_type(&mut control, "rows", false, Outcome::Done);
    until_text(&mut control, "rows", "hello, opened 2");
    close(&mut control, "rows");

    let said = || -> Vec<(String, serde_json::Value, serde_json::Value)> {
        let logged = crate::plugins::logged_by(&daemon, None).into_iter();
        logged
            .filter_map(|record| {
                let event = record["event"].as_str()?.strip_prefix("daemon.type.")?;
                assert_eq!(record["pane"], "rows", "{record}");
                assert_eq!(record["type"], "test.row", "{record}");
                Some((event.to_string(), record["run"].clone(), record["pane_closed"].clone()))
            })
            .collect()
    };
    until("the type's last stop to be logged", || said().len() >= 4, ());
    let said = said();
    let events: Vec<&str> = said.iter().map(|(event, ..)| event.as_str()).collect();
    assert_eq!(events, ["started", "stopped", "restarted", "stopped"]);
    let run = |index: usize| &said[index].1;
    assert!(run(0) == run(1) && run(1) != run(2) && run(2) == run(3), "{said:?}");
    assert_eq!((&said[1].2, &said[3].2), (&"false".into(), &"true".into()));
}

#[test]
fn a_stuck_type_is_freed_by_a_restart() {
    let daemon = daemon_with(&[TYPES]);
    let mut pane = Listening::made(&daemon, "");
    pane.take(HANG);
    pane.press('b', proto::KeyAction::Press);
    pane.until_heard(b"b");
    restart_type(&mut pane.control, "keys", false, Outcome::Done);
    pane.take(COUNT);
    pane.until_says("pressed 1, opened 2", false);
}

#[test]
fn a_plugin_starts_a_type_over_from_its_first_arguments() {
    let daemon = daemon_with(&[TYPES]);
    let mut control = daemon.connect();
    make(&mut control, row("rows", in_new_tab("t1"), "hello"));
    until_drawn(&mut control, "rows", "hello, opened 1");
    for (operation, start_over, shown) in
        [("again", false, "hello, opened 2"), ("over", true, "hello, opened 1")]
    {
        let ended = crate::workspace::eval(
            &mut control,
            &format!(
                "return {{ outcome = zeno.pane.restart_type('rows', {{ start_over = {start_over},
                     operation = '{operation}', await = true }}).outcome }}"
            ),
        );
        assert_eq!(ended["outcome"], "done", "{ended}");
        until_text(&mut control, "rows", shown);
    }
}

#[test]
fn a_type_with_nothing_to_start_is_refused_and_forgets_nothing() {
    let mut daemon = daemon_with(&[TYPES]);
    let mut pane = Listening::made(&daemon, "");
    make(&mut pane.control, create("plain", in_new_tab("t2")));
    let why = restart_type(&mut pane.control, "plain", false, Outcome::Refused);
    assert!(why.contains("nothing to restart"), "{why}");
    pane.take(COUNT);
    pane.until_says("pressed 1, opened 1", false);
    stop(&mut daemon, &mut pane.control);

    daemon.set_environment(TYPES.0, None);
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 2);
    let why = until_some("the plugins to have loaded", || {
        let why = restart_type(&mut control, "keys", true, Outcome::Refused);
        (!why.contains("still loading")).then_some(why)
    });
    assert!(why.contains("No plugin provides"), "{why}");
    stop(&mut daemon, &mut control);

    daemon.set_environment(TYPES.0, Some(TYPES.1));
    daemon.restart();
    pane.reconnect(&daemon);
    until_restored(&mut pane.control, 2);
    pane.take(COUNT);
    pane.until_says("pressed 2, opened 2", false);
}

/// Hands the daemon over to one started with `environment`, as `env` takes it.
pub(crate) fn taken_over_with(daemon: &mut Daemon, environment: &str) -> proto::Answer {
    let program = daemon.root().join("next-daemon");
    let built = env!("CARGO_BIN_EXE_zeno-daemon");
    write_script(&program, &format!("exec env {environment} {built} \"$@\"\n"));
    daemon.replace(Some(&program))
}

/// Whatever becomes of its type, an agent goes on in the same process with the same wait, and
/// reads each line typed into it once.
#[test]
fn a_live_agent_survives_what_becomes_of_its_type() {
    let mut daemon = Daemon::start_detecting_with(&[TYPES]);
    let mut control = daemon.connect();
    let shell = create("keys", in_new_tab("t1"));
    make(&mut control, Create { r#type: Some("test.shell".into()), ..shell });
    daemon.run_agent("keys");
    daemon.set_agent_state("keys", proto::AgentState::Working);
    let report = pane_request::Report {
        pane: "keys".into(),
        waiting: Some("the full gate".into()),
        ..pane_request::Report::default()
    };
    expect(&mut control, pane(pane_request::Request::Report(report)), Outcome::Done);

    let home = daemon.root().join("home");
    let pid = written(&home.join("fake-agent-pid"));
    let heard = home.join("fake-agent-heard");
    let mut expected = written(&heard);
    let mut goes_on = |daemon: &Daemon, after: &str| {
        let line = format!("say after-{after}");
        daemon.type_into("keys", &line);
        expected.push_str(&line);
        expected.push('\n');
        until(
            &format!("the agent to read one line after its type was {after}"),
            || written(&heard) == expected,
            || written(&heard),
        );
        let mut control = daemon.connect();
        until_text(&mut control, "keys", &format!("after-{after}"));
        let state = snapshot(&mut control);
        let record = record(&state, "keys");
        assert_eq!(record.agent_state(), proto::AgentState::Working, "{after}");
        let waiting = record.facts.as_ref().and_then(|facts| facts.waiting.as_deref());
        assert_eq!(waiting, Some("the full gate"), "{after}");
        assert_eq!(written(&home.join("fake-agent-pid")), pid, "{after}");
        assert!(!process_state(pid.trim()).is_empty(), "{after}: the agent ended");
    };
    let press = |daemon: &Daemon, chord: &str| {
        let key = input_event::TypeKey { chord: chord.to_string() };
        Input::connect(daemon.socket_path()).send("keys", Event::TypeKey(key));
    };
    let counts = |daemon: &Daemon, says: &str| {
        press(daemon, COUNT);
        until_says(&mut daemon.connect(), Some((says, false)));
    };

    counts(&daemon, "pressed 1, opened 1");
    press(&daemon, FAIL);
    until_says(&mut control, Some(("Failed on purpose.", true)));
    goes_on(&daemon, "broken");

    let refused = taken_over_with(&mut daemon, &format!("{FAULT}=refuse"));
    assert_eq!(refused.outcome(), Outcome::Refused, "{refused:?}");
    counts(&daemon, "pressed 2, opened 1");
    goes_on(&daemon, "kept-by-a-refusal");
    press(&daemon, HANG);
    goes_on(&daemon, "stuck");
    let failed = taken_over_with(&mut daemon, &format!("{FAULT}=exit-before-ready"));
    assert_eq!(failed.outcome(), Outcome::Refused, "{failed:?}");
    counts(&daemon, "pressed 3, opened 2");
    goes_on(&daemon, "kept-by-a-failure");

    let replaced = taken_over_with(&mut daemon, "");
    assert_eq!(replaced.outcome(), Outcome::Done, "{replaced:?}");
    counts(&daemon, "pressed 4, opened 3");
    goes_on(&daemon, "handed-over");

    let without = taken_over_with(&mut daemon, &format!("-u {TEST_TYPES}"));
    assert_eq!(without.outcome(), Outcome::Done, "{without:?}");
    let mut control = daemon.connect();
    until_says(&mut control, Some(("No plugin provides the pane type test.shell.", true)));
    assert!(keys_of(&mut control).is_empty());
    goes_on(&daemon, "gone");

    let again = taken_over_with(&mut daemon, &format!("{TEST_TYPES}=1"));
    assert_eq!(again.outcome(), Outcome::Done, "{again:?}");
    counts(&daemon, "pressed 5, opened 4");
    goes_on(&daemon, "back");
}

/// It hands over to a daemon from before types, which only a pane of a built-in type can go to.
const TO_AN_OLDER_DAEMON: &str =
    "handoff::an_old_daemons_post_commit_warnings_reach_the_log_after_a_successful_handoff";

/// Runs the tests of `module` again, on daemons whose shells all have the type `copy`, which is the
/// built-in terminal type over again.
fn passes_on_a_copy_of_the_terminal(copy: &str, module: &str) {
    let daemon = daemon_with(&[(TEST_TYPES, copy)]);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    assert_eq!(record(&snapshot(&mut control), "p1").r#type.as_ref().unwrap().name, copy);
    passes_on_a_copy(copy, module);
}

/// Runs the tests of `module` again with `copy` for the built-in type it is a copy of.
fn passes_on_a_copy(copy: &str, module: &str) {
    let run = std::process::Command::new(std::env::current_exe().unwrap())
        .args([module, "--skip", &format!("_{module}"), "--skip", TO_AN_OLDER_DAEMON])
        .env(TEST_TYPES, copy)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success(), "{said}{}", String::from_utf8_lossy(&run.stderr));
    assert!(!said.contains("running 0 tests"), "{module} has no tests: {said}");
}

/// The same for the tests of a canvas.
fn passes_on_a_copy_of_the_canvas(copy: &str) {
    let daemon = daemon_with(&[(TEST_TYPES, copy)]);
    let mut control = daemon.connect();
    let document = proto::CanvasDocument {
        kind: proto::CanvasKind::Markdown.into(),
        body: b"text".to_vec(),
        ..proto::CanvasDocument::default()
    };
    let canvas = pane_request::CreateCanvas {
        pane: "p1".into(),
        placement: Some(in_new_tab("t1")),
        document: Some(document),
        ..pane_request::CreateCanvas::default()
    };
    expect(&mut control, pane(pane_request::Request::CreateCanvas(canvas)), Outcome::Done);
    assert_eq!(record(&snapshot(&mut control), "p1").r#type.as_ref().unwrap().name, copy);
    passes_on_a_copy(copy, "canvas::");
}

#[test]
fn the_canvas_tests_pass_on_a_copy_of_the_canvas() {
    passes_on_a_copy_of_the_canvas("test.canvas");
}

#[test]
fn the_canvas_tests_pass_on_a_copy_of_the_canvas_in_lua() {
    passes_on_a_copy_of_the_canvas(LUA_CANVAS);
}

macro_rules! passes_on_a_copy_of_the_terminal {
    ($($module:ident),+) => {
        /// The modules whose tests are about a shell, whatever its type.
        mod copy_of_the_terminal {
            $(#[test]
            fn $module() {
                let module = concat!(stringify!($module), "::");
                super::passes_on_a_copy_of_the_terminal("test.terminal", module);
            })+
        }

        /// The same with a type in a plugin, so that each shell has a Lua state beside it.
        mod copy_of_the_terminal_in_lua {
            $(#[test]
            fn $module() {
                let module = concat!(stringify!($module), "::");
                super::passes_on_a_copy_of_the_terminal(super::LUA_TERMINAL, module);
            })+
        }
    };
}
passes_on_a_copy_of_the_terminal!(
    flood,
    handoff,
    panes,
    persistence,
    reopen,
    restart,
    streams,
    terminal,
    typing
);
