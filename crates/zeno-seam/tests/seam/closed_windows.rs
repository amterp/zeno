//! A closed window's tabs, as the record of which window holds each tab keeps them (kan
//! a_2Mhi0EZlv).
//!
//! A closed window keeps its tabs and their agents keep running, so the open window has to be
//! able to reach them: list them, close one, move one there, announce an agent there, and ask for
//! the window back by going to one. These drive the window's own command socket the way the CLI
//! does, with a closed window written into the record before it opens.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use prost::Message;
use std::os::unix::net::UnixStream;
use zeno::proto::{
    AttentionChanged, ClosePane, CloseTab, CreateTab, Event, FocusAsking, FocusPane, FocusTab,
    MoveTab, NotReopened, OpenWindow, ReadKeyboardMoves, ReadWindow, ReopenWindow, Request,
    Response, Startup, event, request, response,
};
use zeno::testing::assert_ok;
use zeno_core::composition::holding::{from_toml, to_toml};
use zeno_core::composition::{DaemonId, HeldWindow, Holders, WindowName};
use zeno_core::mirror::backend::TabId;
use zeno_daemon_proto::AgentState;
use zeno_harness::requests::{capture, helper, in_new_tab, make, snapshot};
use zeno_harness::{Daemon, until, until_some};
use zeno_proto::frame::{LARGEST_MESSAGE, read_frame, write_frame};

/// A tab whose window is closed is closed from whichever window was asked.
///
/// The daemon does the closing, and the closed window only remembers the tab. Refusing would
/// leave a tab nothing could close until its window was reopened.
#[test]
fn a_closed_windows_tab_is_closed_from_here() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let ours = open_beside_closed(&daemon, "window-1", "window-8");
    let theirs = a_second_tab_given_to(&ours, "window-8");
    let before = daemon_tabs(&daemon).len();

    let answer =
        ask(&ours, request::Payload::CloseTab(CloseTab { tab_id: theirs, ..CloseTab::default() }));
    assert!(matches!(answer.payload, Some(response::Payload::Ok(_))), "{answer:?}");
    until(
        "the daemon to close the closed window's tab",
        || daemon_tabs(&daemon).len() == before - 1,
        || format!("the daemon still holds {:?}", daemon_tabs(&daemon)),
    );
}

#[test]
fn close_confirmation_includes_a_helper_in_a_closed_window() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let ours = open_beside_closed(&daemon, "window-1", "window-8");
    let parent = panes_listed_in(&listed()[0])[0].clone();
    let mut control = daemon.connect();
    let mut worker = helper("worker", &parent, in_new_tab("helpers-tab"));
    worker.name = Some("builder".into());
    make(&mut control, worker);
    until("the helper's tab to be listed", || listed().iter().any(|tab| tab == "helpers-tab"), ());
    assert_ok(&ask(&ours, move_tab("helpers-tab", "window-8")));
    assert_eq!(pane_of("helpers-tab"), "worker");
    assert!(!listed().iter().any(|tab| tab == "helpers-tab"));

    daemon.type_into("worker", "sleep 60");
    until_some("sleep to be the foreground process", || {
        capture(&mut control, "worker")
            .processes
            .iter()
            .any(|process| process.name == "sleep")
            .then_some(())
    });

    let close = |accepted_helpers| {
        request::Payload::ClosePane(ClosePane {
            pane_id: parent.clone(),
            accepted_helpers,
            ..Default::default()
        })
    };
    let refusal = match answer(close(Vec::new())).payload {
        Some(response::Payload::Failure(refusal)) => refusal,
        other => panic!("closing a pane with a busy helper answered {other:?}"),
    };
    assert!(refusal.reason.contains("builder"), "{refusal:?}");
    assert_eq!(refusal.active_helpers.len(), 1, "{refusal:?}");
    assert_eq!(refusal.active_helpers[0].pane_id, "worker");
    assert_eq!(refusal.active_helpers[0].name, "builder");
    let confirmed = vec!["worker".into()];
    assert!(matches!(
        ask(&ours, close(confirmed.clone())).payload,
        Some(response::Payload::Failure(failure)) if failure.reason.contains("only the window")
    ));
    assert_ok(&answer(close(confirmed)));
}

#[test]
fn close_confirmation_keeps_ordinary_closes_on_older_daemons() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let older = daemon.saying_protocol_minor(29);
    let config = daemon.zeno_config();
    let text = std::fs::read_to_string(&config)
        .unwrap()
        .replace(daemon.socket_path().to_str().unwrap(), older.socket_path().to_str().unwrap());
    std::fs::write(config, text).unwrap();
    open_beside_closed(&daemon, "window-1", "window-8");
    let parent = panes_listed_in(&listed()[0])[0].clone();
    assert_ok(&answer(request::Payload::ClosePane(ClosePane {
        pane_id: parent,
        ..Default::default()
    })));
}

/// A closed window can be given a tab, by name, and it is there when that window reopens. A name
/// no window has, and a pid no open window has, are refused saying so.
#[test]
fn a_tab_moves_to_a_closed_window_by_name() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let ours = open_beside_closed(&daemon, "window-1", "window-8");
    let own = listed().first().cloned().expect("the window holds a tab");

    for (window, why) in
        [("window-77", "no window is called"), ("999999", "no open window has pid")]
    {
        let answer = ask(&ours, move_tab(&own, window));
        match answer.payload {
            Some(response::Payload::Failure(failure)) => assert!(
                failure.reason.contains(why),
                "moving to {window} was refused without saying why: {}",
                failure.reason
            ),
            other => panic!("a tab was moved to {window}, which is not a window: {other:?}"),
        }
    }

    let answer = ask(&ours, move_tab(&own, "window-8"));
    assert!(matches!(answer.payload, Some(response::Payload::Ok(_))), "{answer:?}");
    assert_eq!(holder(&daemon, &own).as_deref(), Some("window-8"));
    assert!(listed().is_empty(), "the tab given to a closed window is still listed here");
}

/// `zeno window` says which tabs a closed window holds, with no pid and no numbers of this
/// window's making.
///
/// This window lists only its own, and any verb works from any window - so a caller needs
/// somewhere to find a name a closed window holds, and its running agents need somewhere to be
/// seen.
#[test]
fn the_window_says_what_a_closed_window_holds() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let ours = open_beside_closed(&daemon, "window-1", "window-8");
    let theirs = a_second_tab_given_to(&ours, "window-8");

    let window = match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => window,
        other => panic!("asking what the window is showing answered {other:?}"),
    };
    assert_eq!(window.name, "window-1");
    let other = window
        .windows
        .iter()
        .find(|other| other.name == "window-8")
        .unwrap_or_else(|| panic!("the closed window is not listed: {:?}", window.windows));
    assert_eq!(other.pid, 0, "a closed window is given a pid");
    assert_eq!(
        other.tabs.iter().map(|tab| tab.tab_id.clone()).collect::<Vec<_>>(),
        vec![theirs.clone()],
        "the closed window's tab is not listed under it"
    );
    assert!(
        other.tabs.iter().all(|tab| tab.place == 0 && tab.panes.iter().all(|pane| pane.place == 0)),
        "another window's tabs carry numbers this window made up: {:?}",
        other.tabs
    );
}

/// Going to a closed window's tab asks for that window to be opened again, onto it.
///
/// A closed window keeps its tabs and its agents keep running, so going to one of them - from a
/// notification, or `zeno tab focus` - is going to that window. Opening one is the shell's, so
/// the core asks.
#[test]
fn going_to_a_closed_windows_tab_reopens_that_window() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let ours = open_beside_closed(&daemon, "window-1", "window-8");
    let theirs = a_second_tab_given_to(&ours, "window-8");
    REOPENED.lock().expect("a panicking test poisoned the log").clear();

    // Twice, as a double click or a click and a command close together would: the window is
    // still opening when the second arrives, and asking twice would open it twice.
    for _ in 0..2 {
        let answer = ask(
            &ours,
            request::Payload::FocusTab(FocusTab { tab_id: theirs.clone(), ..FocusTab::default() }),
        );
        assert!(matches!(answer.payload, Some(response::Payload::Ok(_))), "{answer:?}");
    }
    let reopened = REOPENED.lock().expect("a panicking test poisoned the log").clone();
    assert_eq!(
        reopened.iter().map(|asked| (asked.name.as_str(), asked.show.as_str())).collect::<Vec<_>>(),
        vec![("window-8", theirs.as_str())],
        "going to a closed window's tab did not ask for that window back exactly once"
    );
    assert!(!listed().contains(&theirs), "the closed window's tab was brought here instead");
}

/// A blocked agent in a closed window's tab is announced: the window cannot say anything, and its
/// agents are still running, so without this a blocked agent there would reach nobody.
#[test]
fn a_closed_windows_blocked_agent_is_announced() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_detecting();
    let ours = open_beside_closed(&daemon, "window-1", "window-8");
    let closed = a_second_tab_given_to(&ours, "window-8");
    let pane = pane_of(&closed);
    daemon.run_agent(&pane);

    block(&daemon, &pane);
}

/// Has a pane's agent block, and waits until the app has announced it.
fn block(daemon: &Daemon, pane: &str) {
    ASKED.lock().expect("a panicking test poisoned the log").clear();
    daemon.set_agent_state(pane, AgentState::Blocked);
    until(
        "the blocked agent in the closed window's tab to be announced",
        || {
            ASKED
                .lock()
                .expect("a panicking test poisoned the log")
                .iter()
                .any(|asked| asked.pane_id == pane && asked.state == "blocked")
        },
        || format!("the window says {:?}", state_of(pane)),
    );
}

/// Going to the agent asking for somebody reaches one in a closed window's tab, by asking for that
/// window back onto its pane, as clicking its notification does.
#[test]
fn going_to_an_agent_asking_in_a_closed_window_reopens_that_window() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_detecting();
    let ours = open_beside_closed(&daemon, "window-1", "window-8");
    let closed = a_second_tab_given_to(&ours, "window-8");
    let pane = pane_of(&closed);
    daemon.run_agent(&pane);
    block(&daemon, &pane);
    REOPENED.lock().expect("a panicking test poisoned the log").clear();

    let answer = ask(&ours, request::Payload::FocusAsking(FocusAsking {}));
    match answer.payload {
        Some(response::Payload::Asking(asking)) => assert_eq!(asking.pane_id, pane),
        other => panic!("going to the agent asking answered {other:?}"),
    }
    let reopened = REOPENED.lock().expect("a panicking test poisoned the log").clone();
    assert_eq!(
        reopened.iter().map(|asked| (asked.name.as_str(), asked.show.as_str())).collect::<Vec<_>>(),
        vec![("window-8", pane.as_str())],
        "going to the agent asking did not ask for its window back onto it"
    );
    assert!(!listed().contains(&closed), "the closed window's tab was brought here instead");
}

/// A late focus that asks for a closed window back hands the shell the count it was checked
/// against, and a shell that then drops the ask because of a click leaves the window free to be
/// asked for again at once, rather than after the ask has gone stale.
#[test]
fn a_reopen_the_shell_dropped_can_be_asked_for_again_at_once() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let ours = open_beside_closed(&daemon, "window-1", "window-8");
    let theirs = a_second_tab_given_to(&ours, "window-8");
    let pane = pane_of(&theirs);
    REOPENED.lock().expect("a panicking test poisoned the log").clear();

    let pressed = match answer(request::Payload::ReadKeyboardMoves(ReadKeyboardMoves {})).payload {
        Some(response::Payload::KeyboardMoves(moves)) => moves.by_hand,
        other => panic!("ReadKeyboardMoves answered {other:?}"),
    };
    let mut late = Request::new(request::Payload::FocusPane(FocusPane {
        pane_id: pane.clone(),
        ..FocusPane::default()
    }));
    late.keyboard_unless_moved_since = Some(pressed);
    let answered = zeno::dispatch(&late.encode_to_vec());
    let answered = Response::decode(answered.as_slice()).expect("the core answers");
    assert!(matches!(answered.payload, Some(response::Payload::Ok(_))), "{answered:?}");
    assert_ok(&answer(request::Payload::NotReopened(NotReopened {
        name: "window-8".to_string(),
        keyboard_unless_moved_since: pressed,
    })));
    let again = ask(
        &ours,
        request::Payload::FocusTab(FocusTab { tab_id: theirs.clone(), ..FocusTab::default() }),
    );
    assert!(matches!(again.payload, Some(response::Payload::Ok(_))), "{again:?}");

    let reopened = REOPENED.lock().expect("a panicking test poisoned the log").clone();
    assert_eq!(
        reopened
            .iter()
            .map(|asked| (asked.name.as_str(), asked.keyboard_unless_moved_since))
            .collect::<Vec<_>>(),
        vec![("window-8", Some(pressed)), ("window-8", None)],
        "the late focus's ask did not carry its count, or the dropped ask held back the next"
    );
}

/// A request for a closed window made after a late focus asked for it, but before the shell
/// dropped that ask, is not held back by it: the late ask is outdated by then, and the shell's
/// `NotReopened` for it withdraws only that ask, not the newer one.
#[test]
fn a_newer_ask_for_a_closed_window_outlives_the_outdated_one() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let ours = open_beside_closed(&daemon, "window-1", "window-8");
    let theirs = a_second_tab_given_to(&ours, "window-8");
    let pane = pane_of(&theirs);
    REOPENED.lock().expect("a panicking test poisoned the log").clear();

    let pressed = match answer(request::Payload::ReadKeyboardMoves(ReadKeyboardMoves {})).payload {
        Some(response::Payload::KeyboardMoves(moves)) => moves.by_hand,
        other => panic!("ReadKeyboardMoves answered {other:?}"),
    };
    let mut late = Request::new(request::Payload::FocusPane(FocusPane {
        pane_id: pane.clone(),
        ..FocusPane::default()
    }));
    late.keyboard_unless_moved_since = Some(pressed);
    let answered = zeno::dispatch(&late.encode_to_vec());
    let answered = Response::decode(answered.as_slice()).expect("the core answers");
    assert!(matches!(answered.payload, Some(response::Payload::Ok(_))), "{answered:?}");
    let focus_tab =
        || request::Payload::FocusTab(FocusTab { tab_id: theirs.clone(), ..FocusTab::default() });
    let fresh = ask(&ours, focus_tab());
    assert!(matches!(fresh.payload, Some(response::Payload::Ok(_))), "{fresh:?}");
    assert_ok(&answer(request::Payload::NotReopened(NotReopened {
        name: "window-8".to_string(),
        keyboard_unless_moved_since: pressed,
    })));
    let again = ask(&ours, focus_tab());
    assert!(matches!(again.payload, Some(response::Payload::Ok(_))), "{again:?}");

    let reopened = REOPENED.lock().expect("a panicking test poisoned the log").clone();
    assert_eq!(
        reopened
            .iter()
            .map(|asked| (asked.name.as_str(), asked.keyboard_unless_moved_since))
            .collect::<Vec<_>>(),
        vec![("window-8", Some(pressed)), ("window-8", None)],
        "the outdated ask held back the fresh one, or its withdrawal let a third ask through"
    );
}

/// An ask that carries no count, such as a script going to the agent asking, is held back by a
/// late focus's ask still waiting on the shell, and is asked in its place if the shell drops that
/// one: otherwise neither would open the window.
#[test]
fn an_ask_held_back_by_a_dropped_one_is_asked_in_its_place() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_detecting();
    let ours = open_beside_closed(&daemon, "window-1", "window-8");
    let closed = a_second_tab_given_to(&ours, "window-8");
    let pane = pane_of(&closed);
    daemon.run_agent(&pane);
    block(&daemon, &pane);
    REOPENED.lock().expect("a panicking test poisoned the log").clear();

    let pressed = match answer(request::Payload::ReadKeyboardMoves(ReadKeyboardMoves {})).payload {
        Some(response::Payload::KeyboardMoves(moves)) => moves.by_hand,
        other => panic!("ReadKeyboardMoves answered {other:?}"),
    };
    let mut late = Request::new(request::Payload::FocusPane(FocusPane {
        pane_id: pane.clone(),
        ..FocusPane::default()
    }));
    late.keyboard_unless_moved_since = Some(pressed);
    let answered = zeno::dispatch(&late.encode_to_vec());
    let answered = Response::decode(answered.as_slice()).expect("the core answers");
    assert!(matches!(answered.payload, Some(response::Payload::Ok(_))), "{answered:?}");
    let asking = ask(&ours, request::Payload::FocusAsking(FocusAsking {}));
    assert!(matches!(asking.payload, Some(response::Payload::Asking(_))), "{asking:?}");
    assert_eq!(
        REOPENED.lock().expect("a panicking test poisoned the log").len(),
        1,
        "the script's ask was not held back by the one still waiting on the shell"
    );

    assert_ok(&answer(request::Payload::NotReopened(NotReopened {
        name: "window-8".to_string(),
        keyboard_unless_moved_since: pressed,
    })));
    let reopened = REOPENED.lock().expect("a panicking test poisoned the log").clone();
    assert_eq!(
        reopened
            .iter()
            .map(|asked| (
                asked.name.as_str(),
                asked.show.as_str(),
                asked.keyboard_unless_moved_since
            ))
            .collect::<Vec<_>>(),
        vec![("window-8", pane.as_str(), Some(pressed)), ("window-8", pane.as_str(), None)],
        "the ask held back was lost when the shell dropped the one ahead of it"
    );
}

/// A window opened to show something shows it.
///
/// What a closed window is reopened with when somebody went to one of its tabs from elsewhere.
#[test]
fn a_window_opened_to_show_a_tab_shows_it() {
    let turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let ours = open_beside_closed(&daemon, "window-1", "window-8");
    let first = listed().first().cloned().expect("the window holds a tab");
    let _ = a_second_tab_given_to(&ours, "window-8");
    let moved = ask(&ours, move_tab(&first, "window-8"));
    assert!(matches!(moved.payload, Some(response::Payload::Ok(_))), "{moved:?}");
    assert_ok(&answer(request::Payload::Quitting(zeno::proto::Quitting::default())));

    turn.relaunch();
    zeno::ffi::zeno_set_event_callback(Some(note));
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        state_path: daemon.root().join("window-8.toml").to_string_lossy().into_owned(),
        tab_holders_path: record(&daemon).to_string_lossy().into_owned(),
        show: first.clone(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the reopened window to show the tab it was opened for",
        || showing().as_deref() == Some(first.as_str()),
        || format!("the window shows {:?} and lists {:?}", showing(), listed()),
    );
}

/// Writes a closed window into the record, then opens `name` beside it, listening on a command
/// socket of its own; answers that socket.
fn open_beside_closed(daemon: &Daemon, name: &str, closed: &str) -> PathBuf {
    let arrangement = daemon.root().join(format!("{closed}.toml"));
    std::fs::write(&arrangement, "").expect("a closed window's arrangement can be written");
    let mut holders = Holders::new();
    holders.opened(HeldWindow {
        name: WindowName::new(closed),
        arrangement: arrangement.to_string_lossy().into_owned(),
        socket: String::new(),
        pid: 0,
        install: String::new(),
        focused: 0,
        daemons: std::iter::once(DaemonId::new("local")).collect(),
    });
    write_record(&record(daemon), &holders);

    zeno::ffi::zeno_set_event_callback(Some(note));
    let socket = daemon.root().join(format!("{name}.sock"));
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        state_path: daemon.root().join(format!("{name}.toml")).to_string_lossy().into_owned(),
        tab_holders_path: record(daemon).to_string_lossy().into_owned(),
        command_socket_path: socket.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the window to open onto a tab with a pane in it",
        || listed().first().is_some_and(|tab| !panes_listed_in(tab).is_empty()),
        || format!("the window lists {:?}", listed()),
    );
    socket
}

/// Makes a second tab in this window and moves it to another window by name.
fn a_second_tab_given_to(ours: &Path, window: &str) -> String {
    assert!(matches!(
        ask(
            ours,
            request::Payload::CreateTab(CreateTab { take_focus: true, ..CreateTab::default() })
        )
        .payload,
        Some(response::Payload::Made(_) | response::Payload::Ok(_))
    ));
    // A submit returns with its effect already in the window, so the tab and the pane in it -
    // which callers go on to name - are listed by the time the request is answered.
    assert!(
        listed().len() == 2 && listed().last().is_some_and(|tab| !panes_listed_in(tab).is_empty()),
        "a new tab and its pane were not listed when the request making them was answered: {:?}",
        listed()
    );
    let theirs = listed().last().cloned().expect("just waited for it");
    let moved = ask(ours, move_tab(&theirs, window));
    assert!(matches!(moved.payload, Some(response::Payload::Ok(_))), "{moved:?}");
    assert_eq!(listed().len(), 1, "the tab given away is still listed here");
    theirs
}

/// The first pane in a tab another window holds.
fn pane_of(tab: &str) -> String {
    let window = match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => window,
        other => panic!("asking what the window is showing answered {other:?}"),
    };
    window
        .windows
        .iter()
        .flat_map(|other| other.tabs.iter())
        .find(|held| held.tab_id == tab)
        .and_then(|held| held.panes.first())
        .map_or_else(
            || panic!("no other window lists {tab}: {:?}", window.windows),
            |pane| pane.pane_id.clone(),
        )
}

fn state_of(pane: &str) -> Option<String> {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => {
            window.panes.iter().find(|held| held.pane_id == pane).map(|held| held.state.clone())
        }
        _ => None,
    }
}

fn panes_listed_in(tab: &str) -> Vec<String> {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => window
            .roster
            .iter()
            .flat_map(|roster| roster.tabs.iter())
            .filter(|held| held.tab_id == tab)
            .flat_map(|held| held.panes.iter())
            .map(|pane| pane.pane_id.clone())
            .collect(),
        other => panic!("asking what the window is showing answered {other:?}"),
    }
}

fn move_tab(tab: &str, window: &str) -> request::Payload {
    request::Payload::MoveTab(MoveTab {
        tab_id: tab.to_string(),
        window: window.to_string(),
        ..MoveTab::default()
    })
}

fn holder(daemon: &Daemon, tab: &str) -> Option<String> {
    read_record(&record(daemon)).holder(&TabId::new(tab)).map(ToString::to_string)
}

fn showing() -> Option<String> {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => {
            window.view.map(|view| view.tab_id).filter(|tab| !tab.is_empty())
        }
        _ => None,
    }
}

/// Asks this window over its command socket, the way the CLI does.
fn ask(socket: &Path, payload: request::Payload) -> Response {
    let mut stream = UnixStream::connect(socket).expect("the window is listening");
    write_frame(&mut stream, &Request::new(payload).encode_to_vec())
        .expect("the request can be written");
    let bytes = read_frame(&mut stream, LARGEST_MESSAGE).expect("the window answers");
    Response::decode(bytes.as_slice()).expect("the window answers with a response")
}

fn daemon_tabs(daemon: &Daemon) -> Vec<String> {
    snapshot(&mut daemon.connect()).tabs.into_iter().map(|tab| tab.tab).collect()
}

fn record(daemon: &Daemon) -> PathBuf {
    daemon.root().join("holding/tabs.toml")
}

fn read_record(path: &Path) -> Holders {
    from_toml(&std::fs::read_to_string(path).unwrap_or_default())
        .expect("the record this window writes reads back")
}

fn write_record(path: &Path, holders: &Holders) {
    std::fs::create_dir_all(path.parent().expect("the record is in a directory"))
        .expect("the record's directory can be made");
    std::fs::write(path, to_toml(holders)).expect("the record can be written");
}

fn listed() -> Vec<String> {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => window
            .roster
            .iter()
            .flat_map(|roster| roster.tabs.iter())
            .map(|tab| tab.tab_id.clone())
            .collect(),
        other => panic!("asking what the window is showing answered {other:?}"),
    }
}

static REOPENED: Mutex<Vec<ReopenWindow>> = Mutex::new(Vec::new());
static ASKED: Mutex<Vec<AttentionChanged>> = Mutex::new(Vec::new());

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which
    // is the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    match event.payload {
        Some(event::Payload::ReopenWindow(reopen)) => {
            REOPENED.lock().expect("a panicking test poisoned the log").push(reopen);
        }
        Some(event::Payload::AttentionChanged(asked)) => {
            ASKED.lock().expect("a panicking test poisoned the log").push(asked);
        }
        _ => {}
    }
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    let reply = zeno::dispatch(&bytes);
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}
