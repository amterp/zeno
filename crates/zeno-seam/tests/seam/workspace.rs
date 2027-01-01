//! The windows and the workspace the workstation's daemon keeps follow each other.
//!
//! Every test holds real windows in one session against a real daemon, and reads the daemon's
//! side over a second connection of its own, which is also how a change is made at the daemon
//! by something that is not this window.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use prost::Message;
use zeno::proto::{
    AdjustFontSize, CloseWindow, CreateTab, Event, FocusPane, FocusTab, MoveTab, OpenWindow,
    Quitting, ReadWindow, ReportDisplays, Request, Response, RunAction, SetWindowFrame, SplitPane,
    Startup, WindowFrame, WindowFrameChanged, WindowRect, event, report_displays, request,
    response,
};
use zeno::testing::assert_ok;
use zeno_core::composition::Holders;
use zeno_core::composition::holding::from_toml;
use zeno_daemon_proto::workspace_request::{self as ask, Ask};
use zeno_daemon_proto::workspace_snapshot as wire;
use zeno_daemon_proto::{self as daemon_proto, WorkspaceSnapshot, session_request};
use zeno_harness::requests::{create, in_new_tab, make};
use zeno_harness::{Control, Daemon, PATIENCE, until};

#[test]
fn what_a_person_does_in_a_window_reaches_the_daemons_workspace() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (first, second) = two_windows(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();

    // Opening: both windows, each with its tab, the one in front shown.
    until_workspace(&mut control, "both windows to hold their tabs", |workspace| {
        tabs_of(workspace, "window-1") == [first.clone()]
            && tabs_of(workspace, "window-2") == [second.clone()]
            && workspace.windows.iter().all(|window| window.open)
    });

    // A tab made and switched away from.
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::CreateTab(CreateTab { take_focus: true, ..CreateTab::default() }),
    )));
    until("the first window to hold a second tab", || listed("window-1").len() == 2, String::new);
    let made = listed("window-1").into_iter().find(|tab| tab != &first).expect("the new tab");
    until_workspace(&mut control, "the new tab to be the one shown", |workspace| {
        showing(workspace, "window-1") == Some(made.clone())
    });
    focus_tab("window-1", &first);
    until_workspace(&mut control, "the tab switched to to be the one shown", |workspace| {
        showing(workspace, "window-1") == Some(first.clone())
    });

    // A pane given the keyboard.
    let pane = keyboard_in("window-1").expect("the first window's keyboard is on a pane");
    let panes = || read_window("window-1").panes.into_iter().map(|held| held.pane_id);
    let before: Vec<String> = panes().collect();
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::SplitPane(SplitPane {
            pane_id: pane.clone(),
            side: "right".to_string(),
            ..SplitPane::default()
        }),
    )));
    let other =
        until_some("the tab to hold a second pane", || panes().find(|held| !before.contains(held)));
    for focused in [&other, &pane] {
        assert_ok(&answer(&in_window(
            "window-1",
            request::Payload::FocusPane(FocusPane {
                pane_id: focused.clone(),
                ..FocusPane::default()
            }),
        )));
        until_workspace(
            &mut control,
            "the tab's keyboard pane to be the one focused",
            |workspace| keyboard_pane(workspace, &first).as_ref() == Some(focused),
        );
    }

    // A tab moved to the other window.
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::MoveTab(MoveTab {
            tab_id: made.clone(),
            window: "window-2".to_string(),
            ..MoveTab::default()
        }),
    )));
    until_workspace(&mut control, "the moved tab to be the second window's", |workspace| {
        tabs_of(workspace, "window-1") == [first.clone()]
            && tabs_of(workspace, "window-2") == [second.clone(), made.clone()]
    });

    // Where the window sits.
    report_frame("window-1", rect(40.0, 60.0, 900.0, 700.0), Some("display-1"));
    until_workspace(&mut control, "the window's frame", |workspace| {
        let window = window(workspace, "window-1");
        let frame = window.presentation.as_ref().and_then(|presentation| presentation.frame);
        frame == Some(self::frame(40.0, 60.0, 900.0, 700.0))
            && window.display_id.as_deref() == Some("display-1")
    });

    // Closing: it keeps its tabs and is no longer open.
    assert_ok(&answer(&in_window("window-2", request::Payload::CloseWindow(CloseWindow {}))));
    let closed = until_workspace(&mut control, "the closed window to read closed", |workspace| {
        !window(workspace, "window-2").open
    });
    assert_eq!(tabs_of(&closed, "window-2"), [second, made], "a closed window keeps its tabs");
}

/// The card's first rule: a tab switch and a pane focus change the window at once, whatever
/// the daemon is doing.
#[test]
fn a_tab_switch_shows_at_once_while_the_daemon_holds_every_workspace_request() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (relay, gate) = daemon.holding_requests_where(changes_the_workspace);
    let first = one_window(&daemon, &relay.zeno_config());
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::CreateTab(CreateTab { take_focus: true, ..CreateTab::default() }),
    )));
    until("the window to hold a second tab", || listed("window-1").len() == 2, String::new);
    let made = listed("window-1").into_iter().find(|tab| tab != &first).expect("the new tab");
    until("the daemon to be asked something", || gate.held() > 0, String::new);

    // Answered on this thread, with every workspace request still held at the relay.
    focus_tab("window-1", &first);
    assert_eq!(showing_in("window-1"), Some(first.clone()), "the switch waited on the daemon");
    focus_tab("window-1", &made);
    assert_eq!(showing_in("window-1"), Some(made.clone()), "the switch waited on the daemon");
    let mut control = daemon.connect();
    assert!(
        get(&mut control).windows.is_empty(),
        "the daemon was told of a window while its requests were held"
    );

    gate.release_all();
    until_workspace(&mut control, "the daemon to agree with the window", |workspace| {
        showing(workspace, "window-1") == Some(made.clone())
            && tabs_of(workspace, "window-1").len() == 2
    });
    assert_eq!(showing_in("window-1"), Some(made), "the daemon's answers moved the window");
}

/// A plugin's action runs on the daemon, which hears of a person's tab switch from a queue. One
/// run ahead of that queue would have its own switch undone by the older one.
#[test]
fn an_action_run_after_a_tab_switch_reaches_the_daemon_after_it() {
    const ACTION: &str = r"
zeno.action('back', { title = 'Back to the first tab', run_on = 'workstation' }, function()
  return zeno.tab.focus('t1', { await = true }).outcome
end)
";
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", in_new_tab("t2")));
    let (relay, gate) = daemon.holding_requests_where(|request| {
        matches!(
            &request.service,
            Some(daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
                request: Some(session_request::Request::Workspace(asked)),
            })) if matches!(&asked.ask, Some(Ask::ShowTab(show)) if show.tab == "t2")
        )
    });
    std::fs::write(daemon.root().join("init.lua"), ACTION).expect("the plugin's file");
    one_window(&daemon, &relay.zeno_config());
    until("the window to list both tabs", || listed("window-1").len() == 2, String::new);
    focus_tab("window-1", "t1");
    until_workspace(&mut control, "the daemon to show t1", |workspace| {
        showing(workspace, "window-1").as_deref() == Some("t1")
    });
    let run = in_window(
        "window-1",
        request::Payload::RunAction(RunAction {
            action: "user.back".to_string(),
            ..RunAction::default()
        }),
    );
    until(
        "the action to be there to run",
        || matches!(answer(&run).payload, Some(response::Payload::Ok(_))),
        || format!("{:?}", answer(&run)),
    );
    quiet(&mut control);

    let held = gate.held();
    focus_tab("window-1", "t2");
    until("the switch to be on its way", || gate.held() > held, String::new);
    let running = std::thread::spawn(move || answer(&run));
    let overtaking = Instant::now() + Duration::from_millis(500);
    while !running.is_finished() && Instant::now() < overtaking {
        std::thread::sleep(Duration::from_millis(10));
    }
    gate.release_all();

    assert_ok(&running.join().expect("the action's answer"));
    let settled = quiet(&mut control);
    assert_eq!(showing(&settled, "window-1").as_deref(), Some("t1"));
    until(
        "the window to follow the action",
        || showing_in("window-1").as_deref() == Some("t1"),
        String::new,
    );
}

/// The daemon reports each switch back after the window has moved on. None of those reports
/// may put the window back on a tab the person has since left.
#[test]
fn quick_tab_switches_end_on_the_last_and_never_step_back() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let first = one_window(&daemon, &daemon.zeno_config());
    let mut tabs = vec![first];
    for count in 2..=3 {
        assert_ok(&answer(&in_window(
            "window-1",
            request::Payload::CreateTab(CreateTab { take_focus: true, ..CreateTab::default() }),
        )));
        until("the window to hold another tab", || listed("window-1").len() == count, String::new);
        let made = listed("window-1").into_iter().find(|tab| !tabs.contains(tab));
        tabs.push(made.expect("the new tab"));
    }
    let mut control = daemon.connect();
    until_workspace(&mut control, "the daemon to hold all three", |workspace| {
        tabs_of(workspace, "window-1").len() == 3
    });

    forget_events();
    for _ in 0..20 {
        for tab in &tabs {
            focus_tab("window-1", tab);
        }
    }
    let last = tabs.last().expect("three tabs").clone();
    until_workspace(&mut control, "the daemon to show the last tab", |workspace| {
        showing(workspace, "window-1") == Some(last.clone())
    });
    quiet(&mut control);

    assert_eq!(showing_in("window-1"), Some(last), "an echo put the window on an older tab");
    let order: Vec<String> = views_sent("window-1");
    let expected: Vec<String> = (0..20).flat_map(|_| tabs.clone()).collect();
    assert_eq!(order, expected, "the window showed a tab nobody switched to");
}

#[test]
fn a_change_made_at_the_daemon_changes_the_window_and_is_not_sent_back() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let first = one_window(&daemon, &daemon.zeno_config());
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::CreateTab(CreateTab { take_focus: true, ..CreateTab::default() }),
    )));
    until("the window to hold a second tab", || listed("window-1").len() == 2, String::new);
    let made = listed("window-1").into_iter().find(|tab| tab != &first).expect("the new tab");
    let mut control = daemon.connect();
    until_workspace(&mut control, "the daemon to hold both tabs", |workspace| {
        tabs_of(workspace, "window-1") == [first.clone(), made.clone()]
            && showing(workspace, "window-1") == Some(made.clone())
    });
    quiet(&mut control);

    // Something else shows the other tab.
    change(
        &mut control,
        Ask::ShowTab(ask::ShowTab { window_id: "window-1".to_string(), tab: first.clone() }),
    );
    until(
        "the window to show the tab the daemon named",
        || showing_in("window-1") == Some(first.clone()),
        || format!("it shows {:?}", showing_in("window-1")),
    );

    // Something else puts the second tab first.
    change(
        &mut control,
        Ask::MoveTab(ask::MoveTab {
            tab: made.clone(),
            window_id: "window-1".to_string(),
            before: Some(first.clone()),
        }),
    );
    until(
        "the window to list its tabs in the daemon's order",
        || listed("window-1") == [made.clone(), first.clone()],
        || format!("it lists {:?}", listed("window-1")),
    );
    assert_eq!(showing_in("window-1"), Some(first.clone()), "a reorder changed the tab shown");

    // Something else moves the window.
    change(
        &mut control,
        Ask::SetFrame(ask::SetFrame {
            window_id: "window-1".to_string(),
            frame: Some(frame(100.0, 120.0, 800.0, 600.0)),
            full_screen: false,
            display_id: None,
        }),
    );
    let moved = until_some("the shell to be told to move the window", || {
        frames_sent("window-1").last().copied()
    });
    assert_eq!(moved.frame, Some(rect(100.0, 120.0, 800.0, 600.0)));
    let settled = quiet(&mut control);

    // The shell says where that left the window, in its own coordinates. Its file takes them
    // and the daemon, which chose the place, is told nothing.
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::SetWindowFrame(SetWindowFrame {
            frame: Some(WindowFrame {
                rect: Some(rect(100.0, 262.0, 800.0, 600.0)),
                full_screen: false,
            }),
            top_left: Some(rect(100.0, 120.0, 800.0, 600.0)),
            display_id: None,
            by_system: true,
        }),
    )));
    zeno::testing::flush_arrangements();
    let file = std::fs::read_to_string(arrangement(&daemon, "window-1")).expect("its file");
    assert!(file.contains("y = 262.0"), "the file does not say where the window is:\n{file}");

    let mut again = daemon.connect();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        get(&mut again).workspace_rev,
        settled.workspace_rev,
        "the window answered the daemon's own changes with requests of its own"
    );
}

/// A change at the daemon takes the keyboard from the pane a person is typing in only when it
/// names focus itself: the tab a window shows, or the pane a tab's keyboard is on.
#[test]
fn a_change_at_the_daemon_that_names_no_focus_leaves_the_keyboard_where_it_is() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (first, second) = two_windows(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    until_workspace(&mut control, "both windows to hold their tabs", |workspace| {
        tabs_of(workspace, "window-1") == [first.clone()]
            && tabs_of(workspace, "window-2") == [second.clone()]
    });
    quiet(&mut control);
    let typing_in = keyboard_in("window-1").expect("the first window's keyboard is on a pane");

    // The other window's tab joins this one, ahead of the tab on screen, and the window is
    // moved and its sidebar put away.
    change(
        &mut control,
        Ask::MoveTab(ask::MoveTab {
            tab: second.clone(),
            window_id: "window-1".to_string(),
            before: Some(first.clone()),
        }),
    );
    change(
        &mut control,
        Ask::SetFrame(ask::SetFrame {
            window_id: "window-1".to_string(),
            frame: Some(frame(10.0, 20.0, 700.0, 500.0)),
            full_screen: false,
            display_id: None,
        }),
    );
    let chrome = window(&get(&mut control), "window-1").presentation.clone().expect("its chrome");
    change(
        &mut control,
        Ask::SetPresentation(ask::SetPresentation {
            window_id: "window-1".to_string(),
            presentation: Some(wire::Presentation { sidebar: false, ..chrome }),
        }),
    );
    until(
        "the window to list the tab that joined it",
        || listed("window-1") == [second.clone(), first.clone()],
        || format!("it lists {:?}", listed("window-1")),
    );
    until("the sidebar to be put away", || sidebar_in("window-1") == Some(false), String::new);

    assert_eq!(showing_in("window-1"), Some(first.clone()), "a tab joining took the screen");
    assert_eq!(
        keyboard_in("window-1"),
        Some(typing_in),
        "the keyboard left the pane somebody was typing in"
    );

    // A change that does name focus moves it.
    change(
        &mut control,
        Ask::ShowTab(ask::ShowTab { window_id: "window-1".to_string(), tab: second.clone() }),
    );
    until(
        "the window to show the tab the daemon named",
        || showing_in("window-1") == Some(second.clone()),
        || format!("it shows {:?}", showing_in("window-1")),
    );
}

/// A Lua batch that moves a window and puts its sidebar away reaches the shell as one move and
/// one change of chrome, rather than one for each change it holds.
#[test]
fn a_batch_reaches_the_window_as_one_frame_and_one_sidebar() {
    if !cfg!(target_os = "macos") {
        return;
    }
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let tab = one_window(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    until_workspace(&mut control, "the window to hold its tab", |workspace| {
        tabs_of(workspace, "window-1") == [tab.clone()]
    });
    quiet(&mut control);
    forget_events();

    let source = format!(
        "local r = zeno.workspace.batch({{
           {{ 'window.set_frame', 'window-1', frame = {{ x = 10, y = 30, w = 900, h = 700 }} }},
           {{ 'window.set_sidebar', 'window-1', shown = false }},
           {{ 'tab.focus', '{tab}' }},
         }}, {{ operation = 'pop', await = true }})
         return r.outcome"
    );
    let ran = control.ask(session(session_request::Request::RunLua(session_request::RunLua {
        source,
        ..session_request::RunLua::default()
    })));
    let Some(daemon_proto::answer::Detail::LuaRan(went)) = ran.answer.detail else {
        panic!("Lua returned {:?}", ran.answer);
    };
    assert_eq!(went.json.as_deref(), Some("\"done\""), "{went:?}");
    until("the sidebar to be put away", || sidebar_in("window-1") == Some(false), String::new);
    until("the window to be moved", || !frames_sent("window-1").is_empty(), String::new);
    quiet(&mut control);

    assert_eq!(frames_sent("window-1").len(), 1, "{:?}", frames_sent("window-1"));
    assert_eq!(presentations_sent("window-1"), [false], "one change of chrome");
}

/// A request the daemon refuses is undone here by the workspace its answer carries.
#[test]
fn a_switch_the_daemon_refuses_is_undone() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    // Holds the one request this test is about: showing the tab named below.
    let held_tab: Arc<Mutex<Option<String>>> = Arc::default();
    let named = Arc::clone(&held_tab);
    let (relay, gate) = daemon.holding_requests_where(move |request| {
        let named = named.lock().expect("the held tab").clone();
        matches!(
            &request.service,
            Some(daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
                request: Some(session_request::Request::Workspace(asked)),
            })) if matches!(&asked.ask, Some(Ask::ShowTab(show)) if Some(&show.tab) == named.as_ref())
        )
    });
    let first = one_window(&daemon, &relay.zeno_config());
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::CreateTab(CreateTab { take_focus: true, ..CreateTab::default() }),
    )));
    until("the window to hold a second tab", || listed("window-1").len() == 2, String::new);
    let made = listed("window-1").into_iter().find(|tab| tab != &first).expect("the new tab");
    focus_tab("window-1", &first);
    let mut control = daemon.connect();
    until_workspace(&mut control, "the daemon to show the first tab", |workspace| {
        tabs_of(workspace, "window-1").len() == 2
            && showing(workspace, "window-1") == Some(first.clone())
    });
    quiet(&mut control);

    // The switch is on its way when something else takes the tab out of every window, so the
    // daemon refuses it: it has no such tab to show.
    *held_tab.lock().expect("the held tab") = Some(made.clone());
    forget_events();
    focus_tab("window-1", &made);
    assert_eq!(showing_in("window-1"), Some(made.clone()));
    until("the switch to reach the relay", || gate.held() > 0, String::new);
    change(&mut control, Ask::DropTabs(ask::DropTabs { tabs: vec![made.clone()] }));
    gate.release_all();

    until(
        "the window to go back to the tab the daemon shows",
        || showing_in("window-1") == Some(first.clone()),
        || format!("it shows {:?}", showing_in("window-1")),
    );
    // The tab itself is still there, so the window tells the daemon it holds it.
    until_workspace(&mut control, "the daemon to hold the tab again", |workspace| {
        tabs_of(workspace, "window-1").len() == 2
            && showing(workspace, "window-1") == Some(first.clone())
    });
    assert_eq!(views_sent("window-1"), [made, first]);
}

#[test]
fn a_daemon_that_dies_and_comes_back_is_told_what_happened_meanwhile() {
    let _turn = quiet_session();
    let mut daemon = Daemon::start_built();
    let first = one_window(&daemon, &daemon.zeno_config());
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::CreateTab(CreateTab { take_focus: true, ..CreateTab::default() }),
    )));
    until("the window to hold a second tab", || listed("window-1").len() == 2, String::new);
    let made = listed("window-1").into_iter().find(|tab| tab != &first).expect("the new tab");
    {
        let mut control = daemon.connect();
        until_workspace(&mut control, "the daemon to show the new tab", |workspace| {
            showing(workspace, "window-1") == Some(made.clone())
        });
        quiet(&mut control);
    }
    // Only what the daemon wrote down comes back, and a tab that does not leaves the window.
    let state = daemon.root().join("daemon.state.json");
    let saved = || std::fs::read_to_string(&state).unwrap_or_default();
    until(
        "the daemon to write both tabs down",
        || [&first, &made].iter().all(|tab| saved().contains(tab.as_str())),
        saved,
    );

    daemon.kill();
    focus_tab("window-1", &first);
    assert_eq!(showing_in("window-1"), Some(first.clone()), "the window stopped with its daemon");
    report_frame("window-1", rect(5.0, 6.0, 640.0, 480.0), None);

    daemon.restart();
    let mut control = daemon.connect();
    until_workspace(&mut control, "the daemon to hear of the switch and the frame", |workspace| {
        let frame = window(workspace, "window-1")
            .presentation
            .as_ref()
            .and_then(|presentation| presentation.frame);
        showing(workspace, "window-1") == Some(first.clone())
            && frame == Some(self::frame(5.0, 6.0, 640.0, 480.0))
    });
    assert_eq!(showing_in("window-1"), Some(first), "the daemon coming back moved the window");
}

/// A daemon from before workspaces is asked for none, and the window keeps its arrangement in
/// its file as it always has.
#[test]
fn a_daemon_from_before_workspaces_is_asked_nothing_and_the_file_is_still_written() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let relay = daemon.saying_protocol_minor(daemon_proto::version::WORKSPACES - 1);
    let first = one_window(&daemon, &relay.zeno_config());
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::CreateTab(CreateTab { take_focus: true, ..CreateTab::default() }),
    )));
    until("the window to hold a second tab", || listed("window-1").len() == 2, String::new);
    focus_tab("window-1", &first);
    assert_eq!(showing_in("window-1"), Some(first.clone()));

    let path = arrangement(&daemon, "window-1");
    until(
        "the arrangement file to name the tab shown",
        || {
            std::fs::read_to_string(&path)
                .ok()
                .and_then(|text| zeno_core::composition::saved::from_toml(&text).ok())
                .is_some_and(|saved| {
                    saved.showing.as_ref().map(ToString::to_string) == Some(first.clone())
                })
        },
        || format!("{}", path.display()),
    );
    let mut control = daemon.connect();
    assert!(get(&mut control).windows.is_empty(), "an older daemon was sent workspace requests");
}

#[test]
fn upgrading_to_a_daemon_with_workspaces_keeps_every_open_window() {
    let turn = quiet_session();
    let daemon = Daemon::start_built();
    let relay = daemon.saying_protocol_minor(daemon_proto::version::WORKSPACES - 1);
    let (first, second) = two_windows(&daemon, &relay.zeno_config());
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow {
        state_path: arrangement(&daemon, "window-3").to_string_lossy().into_owned(),
        ..OpenWindow::default()
    }))));
    assert_ok(&answer(&in_window("window-3", request::Payload::CloseWindow(CloseWindow {}))));
    assert_ok(&answer(&Request::new(request::Payload::Quitting(Quitting::default()))));
    let mut control = daemon.connect();
    assert!(get(&mut control).windows.is_empty());

    turn.relaunch();
    assert_eq!(one_window(&daemon, &daemon.zeno_config()), first);
    // The daemon can import the saved windows before the shell opens the second one.
    until_workspace(&mut control, "the daemon to import all three windows", |workspace| {
        workspace.windows.len() == 3
    });
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow {
        state_path: arrangement(&daemon, "window-2").to_string_lossy().into_owned(),
        ..OpenWindow::default()
    }))));

    let settled = quiet(&mut control);
    assert!(window(&settled, "window-1").open);
    let shut = |event: &event::Payload| matches!(event, event::Payload::ShutWindow(_));
    assert_eq!(window_events("window-2", shut), 0, "the daemon shut the second window on launch");
    assert!(window(&settled, "window-2").open);
    assert_eq!(tabs_of(&settled, "window-2"), [second]);
    assert!(!window(&settled, "window-3").open, "the daemon reopened a window closed before quit");
    assert!(!asked_to_open("window-3"));
}

/// Once the daemon holds a window, what it holds wins over what the window's file says when the
/// window attaches.
#[test]
fn a_window_takes_what_the_daemon_holds_for_it_when_it_attaches() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    let links = session_request::Request::SetMachineLinks(daemon_proto::SetMachineLinks::default());
    assert_eq!(control.ask(session(links)).outcome(), daemon_proto::Outcome::Done);
    change(
        &mut control,
        Ask::PutWindow(ask::PutWindow {
            window: Some(wire::Window {
                window_id: "window-1".to_string(),
                title: None,
                tabs: Vec::new(),
                active_tab: None,
                presentation: Some(wire::Presentation {
                    sidebar: false,
                    sidebar_width_points: 260.0,
                    frame: Some(frame(300.0, 200.0, 1000.0, 700.0)),
                    full_screen: false,
                    hidden_collapsed: false,
                    folded_tabs: Vec::new(),
                    needs_you_folded: false,
                }),
                display_id: None,
                last_focused_at_ms: 0,
                floating: Vec::new(),
                open: true,
                focused_float: None,
            }),
        }),
    );

    let first = one_window(&daemon, &daemon.zeno_config());

    let moved = until_some("the shell to be told where the daemon has the window", || {
        frames_sent("window-1").last().copied()
    });
    assert_eq!(moved.frame, Some(rect(300.0, 200.0, 1000.0, 700.0)));
    until("the sidebar to be put away", || sidebar_in("window-1") == Some(false), String::new);
    // The tab the window opened onto is one the daemon had in no window, so the window keeps it.
    let settled =
        until_workspace(&mut control, "the daemon to hold the window's tab", |workspace| {
            tabs_of(workspace, "window-1") == [first.clone()]
        });
    let chrome = window(&settled, "window-1").presentation.clone().expect("its chrome");
    assert!(!chrome.sidebar, "the window's own chrome was written over the daemon's");
    assert_eq!(chrome.frame, Some(frame(300.0, 200.0, 1000.0, 700.0)));
}

/// A window made at the daemon while the app is attached is one the app opens, and a closed one
/// made there is one it can open later. Neither is taken out of the daemon's workspace for
/// being a window the app had never heard of.
#[test]
fn a_window_made_at_the_daemon_is_opened_here_and_kept_there() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let first = one_window(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    until_workspace(&mut control, "the daemon to hold the first window", |workspace| {
        tabs_of(workspace, "window-1") == [first.clone()]
    });
    quiet(&mut control);

    change(&mut control, Ask::PutWindow(ask::PutWindow { window: Some(bare("shelf", false)) }));
    change(&mut control, Ask::PutWindow(ask::PutWindow { window: Some(bare("studio", true)) }));

    until("the shell to be asked for the open one", || asked_to_open("studio"), String::new);
    assert!(arrangement(&daemon, "studio").exists(), "nothing for the shell to open it onto");
    let settled = quiet(&mut control);
    assert!(window(&settled, "studio").open);
    assert!(!window(&settled, "shelf").open);
    assert!(!asked_to_open("shelf"), "a window the daemon has closed was opened");
    assert!(arrangement(&daemon, "shelf").exists(), "the closed one could never be opened");

    // The shell opens it as it opens any closed window: onto the arrangement of that name.
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow {
        state_path: arrangement(&daemon, "studio").to_string_lossy().into_owned(),
        ..OpenWindow::default()
    }))));
    until("the new window to show a tab", || showing_in("studio").is_some(), String::new);
    let own = showing_in("studio").expect("just waited for it");
    let settled = until_workspace(&mut control, "the daemon to hold its tab", |workspace| {
        tabs_of(workspace, "studio") == [own.clone()]
    });
    assert_eq!(tabs_of(&settled, "window-1"), [first]);
    assert!(settled.windows.iter().any(|held| held.window_id == "shelf"));
}

/// Until the windows have taken the daemon's account once, a change saved here is compared
/// with nothing: the daemon's windows that are not open here must not read as dropped.
#[test]
fn a_change_saved_before_the_first_settle_forgets_none_of_the_daemons_windows() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let mut control = configured(&daemon);
    let mut shelf = bare("shelf", false);
    shelf.title = Some("kept".to_string());
    change(&mut control, Ask::PutWindow(ask::PutWindow { window: Some(shelf) }));

    // The display report is the first request owed, and holding it keeps the settle away.
    let (relay, gate) = daemon.holding_requests_where(changes_the_workspace);
    start(&daemon, &relay.zeno_config());
    report_displays(&[display("laptop", rect(0.0, 0.0, 1512.0, 982.0), true)]);
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow::default()))));
    until("the window to open onto a tab", || showing_in("window-1").is_some(), String::new);
    until("a request to be held", || gate.held() > 0, String::new);
    report_frame("window-1", rect(5.0, 6.0, 640.0, 480.0), None);
    gate.release_all();

    until_workspace(&mut control, "the daemon to hold the window's tab", |workspace| {
        !tabs_of(workspace, "window-1").is_empty()
    });
    let settled = quiet(&mut control);
    assert_eq!(window(&settled, "shelf").title.as_deref(), Some("kept"));
}

/// A new daemon has no workspace to answer with when the app connects, and the shell reports its
/// displays before that.
#[test]
fn a_daemon_with_no_workspace_yet_learns_the_displays_reported_at_launch() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    report_displays(&[display("laptop", rect(0.0, 0.0, 1512.0, 982.0), true)]);
    one_window(&daemon, &daemon.zeno_config());

    let mut control = daemon.connect();
    until_workspace(&mut control, "the daemon to hold the display", |workspace| {
        workspace.displays.iter().any(|display| display.display_id == "laptop")
    });
}

/// A window says where it is as it opens. Nobody moved it there, so a frame the daemon
/// already records for it stands, and a window the daemon records no frame for gets this one.
#[test]
fn a_window_opening_keeps_the_daemons_frame_and_gives_one_where_there_is_none() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    until_workspace(&mut control, "the daemon to hold the first window", |workspace| {
        !tabs_of(workspace, "window-1").is_empty()
    });
    quiet(&mut control);
    let recorded = frame(2000.0, 200.0, 1200.0, 800.0);
    let mut studio = bare("studio", false);
    studio.presentation.as_mut().expect("its chrome").frame = Some(recorded);
    change(&mut control, Ask::PutWindow(ask::PutWindow { window: Some(studio) }));
    change(&mut control, Ask::PutWindow(ask::PutWindow { window: Some(bare("shed", false)) }));
    quiet(&mut control);

    for name in ["studio", "shed"] {
        assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow {
            state_path: arrangement(&daemon, name).to_string_lossy().into_owned(),
            ..OpenWindow::default()
        }))));
        // The shell builds its window between opening it in the core and saying where it is.
        std::thread::sleep(Duration::from_millis(20));
        report_opening(name, rect(10.0, 20.0, 900.0, 600.0));
    }

    let settled = until_workspace(&mut control, "the daemon to hold a frame for both", |held| {
        ["studio", "shed"].iter().all(|name| frame_of(held, name).is_some())
    });
    quiet(&mut control);
    assert_eq!(frame_of(&settled, "studio"), Some(recorded), "the file's frame replaced it");
    assert_eq!(frame_of(&settled, "shed"), Some(frame(10.0, 20.0, 900.0, 600.0)));
}

/// A frame reported as nobody's move still says truly whether the window is full-screen.
#[test]
fn leaving_full_screen_is_recorded_however_the_frame_is_reported() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config());
    let at = rect(100.0, 120.0, 800.0, 600.0);
    let report = |full_screen, by_system| {
        assert_ok(&answer(&in_window(
            "window-1",
            request::Payload::SetWindowFrame(SetWindowFrame {
                frame: Some(WindowFrame { rect: Some(at), full_screen }),
                top_left: Some(at),
                display_id: None,
                by_system,
            }),
        )));
    };
    let full_screen = |workspace: &WorkspaceSnapshot| {
        let held = workspace.windows.iter().find(|window| window.window_id == "window-1")?;
        held.presentation.as_ref().map(|chrome| chrome.full_screen)
    };
    let mut control = daemon.connect();
    report(false, false);
    report(true, false);
    until_workspace(&mut control, "the daemon to record full-screen", |held| {
        full_screen(held) == Some(true)
    });

    report(false, true);
    until_workspace(&mut control, "the daemon to record leaving it", |held| {
        full_screen(held) == Some(false)
    });
}

/// A daemon handing its panes to a newer one refuses every change until the new one serves.
/// A change a person makes meanwhile is kept for the new daemon, and the windows are not put
/// back to what the old one held.
#[test]
fn a_change_made_while_the_daemon_hands_over_is_kept() {
    let _turn = quiet_session();
    let mut daemon = Daemon::start_with(
        zeno_harness::built_daemon(),
        &[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-ready")],
    );
    let (first, _second) = two_windows(&daemon, &daemon.zeno_config());
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::CreateTab(CreateTab { take_focus: true, ..CreateTab::default() }),
    )));
    until("the window to hold a second tab", || listed("window-1").len() == 2, String::new);
    let made = listed("window-1").into_iter().find(|tab| tab != &first).expect("the new tab");
    let mut control = daemon.connect();
    until_workspace(&mut control, "the daemon to show the new tab", |workspace| {
        showing(workspace, "window-1") == Some(made.clone())
    });
    quiet(&mut control);
    drop(control);

    let replacing = daemon.start_replacing(None);
    daemon.paused();
    focus_tab("window-1", &first);
    assert_ok(&answer(&in_window("window-2", request::Payload::CloseWindow(CloseWindow {}))));
    // Long enough for the old daemon to refuse both and for a settle to have followed.
    std::thread::sleep(Duration::from_millis(700));
    let shows = showing_in("window-1");
    let reopened = asked_to_open("window-2");
    daemon.resume();
    daemon.finish_replacing(replacing);

    assert_eq!(shows, Some(first.clone()), "the switch was undone while the daemon handed over");
    assert!(!reopened, "the window closed while the daemon handed over was asked for again");
    let mut control = daemon.connect();
    until_workspace(&mut control, "the new daemon to hold both changes", |workspace| {
        showing(workspace, "window-1") == Some(first.clone()) && !window(workspace, "window-2").open
    });
}

/// A tab moved from one window to another is one change at the daemon. At no moment is it
/// in neither window there, whatever else is being applied here while it moves.
#[test]
fn a_tab_moved_between_windows_is_never_out_of_both_at_the_daemon() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (first, _second) = two_windows(&daemon, &daemon.zeno_config());
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::CreateTab(CreateTab { take_focus: true, ..CreateTab::default() }),
    )));
    until("the window to hold a second tab", || listed("window-1").len() == 2, String::new);
    let made = listed("window-1").into_iter().find(|tab| tab != &first).expect("the new tab");
    let mut control = daemon.connect();
    until_workspace(&mut control, "the daemon to hold both tabs", |workspace| {
        tabs_of(workspace, "window-1").len() == 2
    });
    quiet(&mut control);

    let stop = Arc::new(AtomicBool::new(false));
    let watching = {
        let (stop, made, mut reader) = (Arc::clone(&stop), made.clone(), daemon.connect());
        std::thread::spawn(move || {
            let (mut dropped, mut was_gone) = (0, false);
            while !stop.load(Ordering::SeqCst) {
                let held = get(&mut reader);
                let gone =
                    !held.windows.iter().flat_map(|window| &window.tabs).any(|tab| tab.id == made);
                dropped += usize::from(gone && !was_gone);
                was_gone = gone;
            }
            dropped
        })
    };
    // Something else changes the workspace before each move, so that the daemon's account is
    // often being applied here while the tab is between the two windows.
    let mut other = daemon.connect();
    for turn in 0..200_u32 {
        change(
            &mut other,
            Ask::SetFrame(ask::SetFrame {
                window_id: "window-2".to_string(),
                frame: Some(frame(f64::from(turn), 20.0, 700.0, 500.0)),
                full_screen: false,
                display_id: None,
            }),
        );
        let to = if turn % 2 == 0 { "window-2" } else { "window-1" };
        assert_ok(&answer(&in_window(
            "window-1",
            request::Payload::MoveTab(MoveTab {
                tab_id: made.clone(),
                window: to.to_string(),
                ..MoveTab::default()
            }),
        )));
    }
    let settled = quiet(&mut control);
    stop.store(true, Ordering::SeqCst);
    let dropped = watching.join().expect("the watcher to end");

    assert!(tabs_of(&settled, "window-1").contains(&made), "the tab ended in the wrong window");
    assert_eq!(dropped, 0, "the daemon held the tab in no window while it moved");
}

#[test]
fn unplugged_resize_keeps_the_saved_frame_and_leaves_restoration_to_the_shell() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let tab = one_window(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    until_open_window(&mut control, "window-1", &tab);

    let laptop = display("laptop", rect(0.0, 0.0, 1512.0, 982.0), true);
    let desk = display("desk", rect(1512.0, 0.0, 2560.0, 1440.0), false);
    report_displays(&[laptop.clone(), desk.clone()]);
    until_workspace(&mut control, "the daemon to hold the initial displays", |workspace| {
        workspace.displays.len() == 2
    });

    let on_the_desk = rect(2000.0, 100.0, 1200.0, 1200.0);
    let recorded_frame = frame(2000.0, 100.0, 1200.0, 1200.0);
    report_frame("window-1", on_the_desk, Some("desk"));
    until_workspace(&mut control, "the daemon to hold the desk frame", |workspace| {
        let saved = window(workspace, "window-1");
        saved.display_id.as_deref() == Some("desk")
            && saved.presentation.as_ref().and_then(|presentation| presentation.frame)
                == Some(recorded_frame)
    });
    quiet(&mut control);
    forget_events();

    report_displays_and_frames(std::slice::from_ref(&laptop), &[("window-1", on_the_desk)]);
    let fitted = frames_sent("window-1").last().copied().expect("the window was left off screen");
    let fitted = fitted.frame.expect("a frame to move to");
    assert!(
        fitted.x >= 0.0 && fitted.x + fitted.width <= 1512.0,
        "the window was not brought onto the display that is left: {fitted:?}"
    );
    until_workspace(&mut control, "the daemon to hold one display", |workspace| {
        workspace.displays.len() == 1
    });

    report_frame("window-1", rect(90.0, 40.0, 1150.0, 900.0), Some("laptop"));
    quiet(&mut control);
    let restored = rect(1970.0, 50.0, 1250.0, 1280.0);
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::SetWindowFrame(SetWindowFrame {
            frame: Some(WindowFrame { rect: Some(restored), full_screen: false }),
            top_left: Some(restored),
            display_id: Some("desk".to_string()),
            by_system: true,
        }),
    )));
    forget_events();
    report_displays_and_frames(&[laptop, desk], &[("window-1", restored)]);
    let settled = until_workspace(&mut control, "the daemon to hold both displays", |workspace| {
        workspace.displays.len() == 2
    });
    let saved = window(&settled, "window-1");
    assert_eq!(
        saved.presentation.as_ref().and_then(|presentation| presentation.frame),
        Some(recorded_frame),
        "resizing on the laptop replaced the desk frame"
    );
    assert_eq!(saved.display_id.as_deref(), Some("desk"));
    assert!(frames_sent("window-1").is_empty(), "Zeno moved a frame the shell already restored");

    report_frame("window-1", restored, Some("desk"));
    until_workspace(&mut control, "a manual move after the desk display returns", |workspace| {
        window(workspace, "window-1").presentation.as_ref().and_then(|p| p.frame)
            == Some(frame(restored.x, restored.y, restored.width, restored.height))
    });
}

// The session.

/// A session whose panes are not watched for bridges and whose frames are sent without the
/// wait that makes a drag one request.
pub(crate) fn quiet_session() -> zeno::testing::Turn {
    let turn = zeno::testing::fresh_session();
    zeno::testing::set_typeable_deadline(Duration::ZERO);
    zeno::testing::set_workspace_frame_settle(Duration::ZERO);
    turn
}

pub(crate) fn start(daemon: &Daemon, config: &std::path::Path) {
    forget_events();
    zeno::ffi::zeno_set_event_callback(Some(note));
    assert_ok(&answer(&Request::new(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        state_path: arrangement(daemon, "window-1").to_string_lossy().into_owned(),
        tab_holders_path: daemon.root().join("holding/tabs.toml").to_string_lossy().into_owned(),
        ..Startup::default()
    }))));
}

fn arrangement(daemon: &Daemon, window: &str) -> PathBuf {
    daemon.root().join(format!("windows/{window}.toml"))
}

/// Opens `window-1` onto a tab, and answers the tab.
pub(crate) fn one_window(daemon: &Daemon, config: &std::path::Path) -> String {
    start(daemon, config);
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow::default()))));
    until("the first window to open onto a tab", || showing_in("window-1").is_some(), String::new);
    showing_in("window-1").expect("just waited for it")
}

/// Opens `window-1` and `window-2`, each onto a tab of its own, and answers the two tabs.
pub(crate) fn two_windows(daemon: &Daemon, config: &std::path::Path) -> (String, String) {
    let first = one_window(daemon, config);
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow {
        state_path: arrangement(daemon, "window-2").to_string_lossy().into_owned(),
        ..OpenWindow::default()
    }))));
    until(
        "the second window to open onto a tab of its own",
        || showing_in("window-2").is_some_and(|tab| tab != first),
        String::new,
    );
    (first, showing_in("window-2").expect("just waited for it"))
}

/// A connection that hears `daemon`'s log, for [`until_plugins_pushed`]. Made before the window
/// opens, since the daemon replays only so much of its log.
pub(crate) fn following_log(daemon: &Daemon) -> Control {
    let mut log = daemon.connect();
    let follow = session_request::FollowLog { after: None };
    let follow = session_request::Request::FollowLog(follow);
    let followed = log.ask(zeno_harness::requests::session(follow));
    assert_eq!(followed.outcome(), daemon_proto::Outcome::Done);
    log
}

/// Waits for the window's first push to a daemon with plugins of its own. The push makes the
/// daemon the workstation's, which loads every plugin again and ends any handler that is
/// waiting, and the window runs actions before it has pushed.
pub(crate) fn until_plugins_pushed(log: &mut Control) {
    log.logged_until("session.set_plugins", PATIENCE);
}

pub(crate) fn in_window(window: &str, payload: request::Payload) -> Request {
    Request::new(payload).for_window(window)
}

pub(crate) fn answer(request: &Request) -> Response {
    let reply = zeno::dispatch(&request.encode_to_vec());
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}

pub(crate) fn focus_tab(window: &str, tab: &str) {
    assert_ok(&answer(&in_window(
        window,
        request::Payload::FocusTab(FocusTab { tab_id: tab.to_string(), ..FocusTab::default() }),
    )));
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> WindowRect {
    WindowRect { x, y, width, height }
}

/// Reports a window's frame as a shell does, the same rectangle in both coordinates.
fn report_frame(window: &str, at: WindowRect, display: Option<&str>) {
    assert_ok(&answer(&in_window(
        window,
        request::Payload::SetWindowFrame(SetWindowFrame {
            frame: Some(WindowFrame { rect: Some(at), full_screen: false }),
            top_left: Some(at),
            display_id: display.map(ToString::to_string),
            by_system: false,
        }),
    )));
}

/// Says where a window opened, as a shell does once it has built it: a place nobody chose.
fn report_opening(window: &str, at: WindowRect) {
    assert_ok(&answer(&in_window(
        window,
        request::Payload::SetWindowFrame(SetWindowFrame {
            frame: Some(WindowFrame { rect: Some(at), full_screen: false }),
            top_left: Some(at),
            display_id: None,
            by_system: true,
        }),
    )));
}

pub(crate) fn display(id: &str, frame: WindowRect, primary: bool) -> report_displays::Display {
    report_displays::Display {
        id: id.to_string(),
        name: id.to_string(),
        frame: Some(frame),
        visible_frame: Some(frame),
        scale: 2.0,
        primary,
    }
}

pub(crate) fn report_displays(displays: &[report_displays::Display]) {
    report_displays_and_frames(displays, &[]);
}

fn report_displays_and_frames(
    displays: &[report_displays::Display],
    frames: &[(&str, WindowRect)],
) {
    assert_ok(&answer(&Request::new(request::Payload::ReportDisplays(ReportDisplays {
        displays: displays.to_vec(),
        windows: frames
            .iter()
            .map(|(name, frame)| report_displays::Window {
                name: (*name).to_string(),
                frame: Some(*frame),
            })
            .collect(),
    }))));
}

pub(crate) fn read_window(window: &str) -> zeno::proto::Window {
    match answer(&in_window(window, request::Payload::ReadWindow(ReadWindow::default()))).payload {
        Some(response::Payload::Window(answer)) => answer,
        other => panic!("asking {window} what it shows answered {other:?}"),
    }
}

/// The tabs a window lists, in its order.
pub(crate) fn listed(window: &str) -> Vec<String> {
    read_window(window)
        .roster
        .iter()
        .flat_map(|roster| roster.tabs.iter())
        .map(|tab| tab.tab_id.clone())
        .collect()
}

// What the shell was sent.

static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which
    // is the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(event);
}

fn forget_events() {
    EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
}

/// Whether a daemon has connected since [`forget_events`], which is said once a window has taken
/// in all the daemon holds.
fn reconnected() -> bool {
    let events = EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    events.iter().any(|event| {
        matches!(&event.payload, Some(event::Payload::BackendHealth(health))
            if health.state == "connected")
    })
}

pub(crate) fn last_view(window: &str) -> Option<zeno::proto::ViewChanged> {
    let events = EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    events.iter().rev().find_map(|event| match &event.payload {
        Some(event::Payload::ViewChanged(view)) if event.window == window => Some(view.clone()),
        _ => None,
    })
}

/// Every roster a window has been sent, oldest first.
pub(crate) fn rosters(window: &str) -> Vec<zeno::proto::RosterChanged> {
    let events = EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    events
        .iter()
        .filter(|event| event.window == window)
        .filter_map(|event| match &event.payload {
            Some(event::Payload::RosterChanged(roster)) => Some(roster.clone()),
            _ => None,
        })
        .collect()
}

/// The tab a window was last told it shows.
pub(crate) fn showing_in(window: &str) -> Option<String> {
    let view = last_view(window)?;
    view.tree.as_ref()?;
    Some(view.tab_id)
}

/// The pane a window's keyboard is on, from the last view sent to it.
pub(crate) fn keyboard_in(window: &str) -> Option<String> {
    crate::view::keyboard_pane(&last_view(window)?)
}

/// Whether a window's sidebar is open, as the shell was last told.
fn sidebar_in(window: &str) -> Option<bool> {
    let events = EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    events.iter().rev().find_map(|event| match &event.payload {
        Some(event::Payload::PresentationChanged(chrome)) if event.window == window => {
            Some(chrome.sidebar)
        }
        _ => None,
    })
}

/// Whether the sidebar was open in each change of chrome the shell was told of.
fn presentations_sent(window: &str) -> Vec<bool> {
    let events = EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    events
        .iter()
        .filter(|event| event.window == window)
        .filter_map(|event| match &event.payload {
            Some(event::Payload::PresentationChanged(chrome)) => Some(chrome.sidebar),
            _ => None,
        })
        .collect()
}

/// The tab each view sent to a window showed, one entry per change of tab.
fn views_sent(window: &str) -> Vec<String> {
    let events = EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut tabs: Vec<String> = events
        .iter()
        .filter(|event| event.window == window)
        .filter_map(|event| match &event.payload {
            Some(event::Payload::ViewChanged(view)) => Some(view.tab_id.clone()),
            _ => None,
        })
        .collect();
    tabs.dedup();
    tabs
}

/// Every frame the shell was told to move a window to.
fn frames_sent(window: &str) -> Vec<WindowFrameChanged> {
    let events = EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    events
        .iter()
        .filter(|event| event.window == window)
        .filter_map(|event| match &event.payload {
            Some(event::Payload::WindowFrameChanged(moved)) => Some(*moved),
            _ => None,
        })
        .collect()
}

/// Whether the shell was asked to open a window by this name.
fn asked_to_open(window: &str) -> bool {
    let events = EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    events.iter().any(|event| {
        matches!(&event.payload, Some(event::Payload::ReopenWindow(asked)) if asked.name == window)
    })
}

fn until_some<T>(what: &str, mut read: impl FnMut() -> Option<T>) -> T {
    let mut found = None;
    until(
        what,
        || {
            found = read();
            found.is_some()
        },
        String::new,
    );
    found.expect("just waited for it")
}

// The daemon's side.

fn session(request: session_request::Request) -> daemon_proto::request::Service {
    daemon_proto::request::Service::Session(daemon_proto::SessionRequest { request: Some(request) })
}

fn asking(ask: Ask) -> daemon_proto::request::Service {
    session(session_request::Request::Workspace(daemon_proto::WorkspaceRequest {
        base_rev: None,
        ask: Some(ask),
    }))
}

/// The workspace as the daemon holds it, or an empty one while it keeps none.
pub(crate) fn get(control: &mut Control) -> WorkspaceSnapshot {
    match control.ask(asking(Ask::Get(ask::Get {}))).answer.detail {
        Some(daemon_proto::answer::Detail::Workspace(workspace)) => workspace,
        _ => WorkspaceSnapshot::default(),
    }
}

/// Changes the workspace as something other than this window does.
pub(crate) fn change(control: &mut Control, ask: Ask) {
    let asked = control.ask(asking(ask));
    assert_eq!(asked.outcome(), daemon_proto::Outcome::Done, "{}", asked.answer.reason);
}

pub(crate) fn until_workspace(
    control: &mut Control,
    what: &str,
    reached: impl Fn(&WorkspaceSnapshot) -> bool,
) -> WorkspaceSnapshot {
    let mut last = WorkspaceSnapshot::default();
    until(
        what,
        || {
            last = get(control);
            reached(&last)
        },
        String::new,
    );
    last
}

pub(crate) fn until_open_window(control: &mut Control, name: &str, tab: &str) {
    until_workspace(control, &format!("the daemon to show {tab} in {name}"), |workspace| {
        workspace.windows.iter().any(|window| {
            window.window_id == name && window.open && window.active_tab.as_deref() == Some(tab)
        })
    });
}

/// Waits until the workspace has stopped changing, and answers it.
pub(crate) fn quiet(control: &mut Control) -> WorkspaceSnapshot {
    let mut last = get(control);
    let mut still = 0;
    until(
        "the workspace to stop changing",
        || {
            std::thread::sleep(Duration::from_millis(50));
            let now = get(control);
            still = if now.workspace_rev == last.workspace_rev { still + 1 } else { 0 };
            last = now;
            still >= 4
        },
        String::new,
    );
    last
}

pub(crate) fn window<'a>(workspace: &'a WorkspaceSnapshot, name: &str) -> &'a wire::Window {
    workspace
        .windows
        .iter()
        .find(|window| window.window_id == name)
        .unwrap_or_else(|| panic!("the daemon holds no {name}: {workspace:?}"))
}

pub(crate) fn tabs_of(workspace: &WorkspaceSnapshot, name: &str) -> Vec<String> {
    let held = workspace.windows.iter().find(|window| window.window_id == name);
    held.map(|window| window.tabs.iter().map(|tab| tab.id.clone()).collect()).unwrap_or_default()
}

fn showing(workspace: &WorkspaceSnapshot, name: &str) -> Option<String> {
    let held = workspace.windows.iter().find(|window| window.window_id == name);
    held.and_then(|window| window.active_tab.clone())
}

/// The pane a tab's keyboard region is on, as the daemon holds it.
fn keyboard_pane(workspace: &WorkspaceSnapshot, tab: &str) -> Option<String> {
    workspace
        .windows
        .iter()
        .flat_map(|window| &window.tabs)
        .find(|held| held.id == tab)?
        .regions
        .iter()
        .find(|region| region.keyboard)?
        .pane
        .clone()
}

/// A connection to a daemon told to keep a workspace, before any window has attached to it.
pub(crate) fn configured(daemon: &Daemon) -> Control {
    let mut control = daemon.connect();
    let links = session_request::Request::SetMachineLinks(daemon_proto::SetMachineLinks::default());
    assert_eq!(control.ask(session(links)).outcome(), daemon_proto::Outcome::Done);
    control
}

pub(crate) fn until_pane_is_saved(daemon: &Daemon, pane: &str) {
    let state = daemon.socket_path().with_extension("state.json");
    let saved = || std::fs::read_to_string(&state).unwrap_or_default();
    until(
        &format!("the daemon to save pane {pane}"),
        || {
            serde_json::from_str::<serde_json::Value>(&saved()).is_ok_and(|state| {
                state["panes"].as_array().is_some_and(|panes| {
                    panes.iter().any(|entry| entry["pane"].as_str() == Some(pane))
                })
            })
        },
        saved,
    );
}

fn frame_of(workspace: &WorkspaceSnapshot, name: &str) -> Option<wire::Frame> {
    window(workspace, name).presentation.as_ref().and_then(|chrome| chrome.frame)
}

/// A window with no tabs, as something other than this app would add one.
pub(crate) fn bare(name: &str, open: bool) -> wire::Window {
    wire::Window {
        window_id: name.to_string(),
        title: None,
        tabs: Vec::new(),
        active_tab: None,
        presentation: Some(wire::Presentation {
            sidebar: true,
            sidebar_width_points: 260.0,
            frame: None,
            full_screen: false,
            hidden_collapsed: false,
            folded_tabs: Vec::new(),
            needs_you_folded: false,
        }),
        display_id: None,
        last_focused_at_ms: 0,
        floating: Vec::new(),
        open,
        focused_float: None,
    }
}

fn frame(x: f64, y: f64, width: f64, height: f64) -> wire::Frame {
    wire::Frame { x_points: x, y_points: y, width_points: width, height_points: height }
}

/// A request that changes the workspace, which is every one of them but a read.
fn changes_the_workspace(request: &daemon_proto::Request) -> bool {
    matches!(
        &request.service,
        Some(daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
            request: Some(session_request::Request::Workspace(asked)),
        })) if !matches!(asked.ask, Some(Ask::Get(_)))
    )
}

#[test]
fn a_workspace_close_waits_for_the_shell_to_accept_it() {
    use zeno::proto::StillOpen;
    use zeno_api::{self as api, workspace_request as wire};

    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (_first, second) = two_windows(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    until_open_window(&mut control, "window-2", &second);
    let before = quiet(&mut control);
    assert!(window(&before, "window-2").open);

    for accept in [false, true] {
        let mut client = daemon.api();
        let asked = api::request::Request::Workspace(api::WorkspaceRequest {
            request: Some(wire::Request::Change(wire::Change {
                guards: None,
                request: Some(wire::change::Request::WindowClose(wire::WindowTarget {
                    window: "window-2".into(),
                })),
            })),
        });
        let old = window_events("window-2", |event| matches!(event, event::Payload::ShutWindow(_)));
        let answered = std::thread::scope(|scope| {
            let closing = scope.spawn(move || client.ask(asked));
            until(
                "the shell to receive the close",
                || {
                    window_events("window-2", |event| {
                        matches!(event, event::Payload::ShutWindow(_))
                    }) > old
                },
                String::new,
            );
            assert_eq!(get(&mut control), before, "a close pending in the shell changed the state");
            let report = if accept {
                request::Payload::CloseWindow(CloseWindow {})
            } else {
                request::Payload::StillOpen(StillOpen {})
            };
            assert_ok(&answer(&in_window("window-2", report)));
            closing.join().unwrap()
        });
        if accept {
            assert_eq!(answered.outcome(), api::Outcome::Done);
            let closed = quiet(&mut control);
            assert!(!window(&closed, "window-2").open);
            assert_eq!(tabs_of(&closed, "window-2"), std::slice::from_ref(&second));
        } else {
            assert_eq!(answered.outcome(), api::Outcome::Refused);
            assert!(answered.answer.reason.contains("sheet"), "{:?}", answered.answer);
            assert_eq!(quiet(&mut control), before);
        }
    }
}

/// The window asked its machine for a first tab as it opened, which it otherwise does once.
#[test]
fn a_window_whose_only_tab_the_daemon_hides_opens_a_fresh_one() {
    use zeno_api::{self as api, workspace_request as wire};

    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let first = one_window(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    until_open_window(&mut control, "window-1", &first);
    quiet(&mut control);

    let hidden = daemon.api().ask(api::request::Request::Workspace(api::WorkspaceRequest {
        request: Some(wire::Request::Change(wire::Change {
            guards: None,
            request: Some(wire::change::Request::TabHide(wire::TabTarget { tab: first.clone() })),
        })),
    }));
    assert_eq!(hidden.outcome(), api::Outcome::Done, "{:?}", hidden.answer);
    until(
        "the window to open a fresh tab",
        || matches!(listed("window-1").as_slice(), [tab] if tab != &first),
        || format!("{:?}", listed("window-1")),
    );
    let settled = quiet(&mut control);
    assert_eq!(tabs_of(&settled, "window-1"), listed("window-1"));
}

fn size_at_the_daemon(daemon: &Daemon, pane: &str, offset_points: i32) {
    use zeno_api::{self as api, workspace_request as wire};

    let size = Some(wire::pane_set_font_size::Size::OffsetPoints(offset_points));
    let asked = wire::PaneSetFontSize { pane: pane.into(), size };
    let sized = daemon.api().ask(api::request::Request::Workspace(api::WorkspaceRequest {
        request: Some(wire::Request::Change(wire::Change {
            guards: None,
            request: Some(wire::change::Request::PaneSetFontSize(asked)),
        })),
    }));
    assert_eq!(sized.outcome(), api::Outcome::Done, "{:?}", sized.answer);
}

/// The size of each pane in the window's published view, and of each sized pane at the daemon.
fn sizes(window: &str, control: &mut Control) -> (BTreeMap<String, i32>, BTreeMap<String, i32>) {
    let view = last_view(window);
    let shown = view.iter().flat_map(|view| crate::view::panes(view));
    let shown = shown.map(|pane| (pane.pane_id.clone(), pane.font_size_offset)).collect();
    let held = get(control).font_sizes;
    (shown, held.into_iter().map(|size| (size.pane, size.offset_points)).collect())
}

fn press_larger(window: &str) {
    press_size(window, "larger");
}

fn press_size(window: &str, change: &str) {
    let change = AdjustFontSize { change: change.into() };
    assert_ok(&answer(&in_window(window, request::Payload::AdjustFontSize(change))));
}

#[test]
fn a_size_set_at_the_daemon_shows_and_outlives_a_chord_pressed_at_the_same_moment() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (relay, gate) = daemon.holding_requests_where(|request| {
        use daemon_proto::{Request, request::Service, session_request::Request as Session};
        matches!(request, Request { service: Some(Service::Session(session)), .. }
            if matches!(&session.request, Some(Session::Workspace(asked))
                if matches!(&asked.ask, Some(Ask::PutShared(shared))
                    if shared.font_sizes.iter().any(|size| size.offset_points == 1))))
    });
    let tab = one_window(&daemon, &relay.zeno_config());
    let mut control = daemon.connect();
    until_open_window(&mut control, "window-1", &tab);
    let first = keyboard_in("window-1").expect("the window's keyboard is on a pane");
    let split = SplitPane { side: "right".into(), take_focus: true, ..SplitPane::default() };
    assert_ok(&answer(&in_window("window-1", request::Payload::SplitPane(split))));
    let second = until_some("the split's pane to have the keyboard", || {
        keyboard_in("window-1").filter(|pane| pane != &first)
    });
    quiet(&mut control);

    size_at_the_daemon(&daemon, &first, 4);
    let expected = BTreeMap::from([(first.clone(), 4), (second.clone(), 0)]);
    until("the window to show it", || sizes("window-1", &mut control).0 == expected, String::new);

    // The app's request to record the chord is on its way when the daemon sizes the other pane.
    press_larger("window-1");
    until("the chord's size to be sent", || gate.held() > 0, String::new);
    size_at_the_daemon(&daemon, &first, 7);
    gate.release_all();
    let expected = BTreeMap::from([(first, 7), (second, 1)]);
    until(
        "both sizes to hold in the window and at the daemon",
        || sizes("window-1", &mut control) == (expected.clone(), expected.clone()),
        || format!("{expected:?}"),
    );
}

#[test]
fn a_size_put_back_while_the_first_change_is_on_its_way_stays_put_back() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (relay, gate) = daemon.holding_requests_where(|request| {
        use daemon_proto::{Request, request::Service, session_request::Request as Session};
        matches!(request, Request { service: Some(Service::Session(session)), .. }
            if matches!(&session.request, Some(Session::Workspace(asked))
                if matches!(&asked.ask, Some(Ask::PutShared(shared))
                    if !shared.font_sizes.is_empty())))
    });
    let tab = one_window(&daemon, &relay.zeno_config());
    let mut control = daemon.connect();
    until_open_window(&mut control, "window-1", &tab);
    let pane = keyboard_in("window-1").expect("the window's keyboard is on a pane");
    quiet(&mut control);

    press_larger("window-1");
    until("the larger size to be sent", || gate.held() > 0, String::new);
    press_size("window-1", "reset");
    gate.release_all();
    quiet(&mut control);
    let expected = (BTreeMap::from([(pane, 0)]), BTreeMap::new());
    until(
        "the pane's own size to hold in the window and at the daemon",
        || sizes("window-1", &mut control) == expected,
        || format!("{expected:?}"),
    );
}

#[test]
fn a_size_set_while_zeno_was_not_running_beats_the_one_in_the_windows_file() {
    let turn = quiet_session();
    let daemon = Daemon::start_built();
    let config = daemon.zeno_config();
    let tab = one_window(&daemon, &config);
    let mut control = daemon.connect();
    until_open_window(&mut control, "window-1", &tab);
    let pane = keyboard_in("window-1").expect("the window's keyboard is on a pane");
    press_larger("window-1");
    until("the daemon to hold it", || get(&mut control).font_sizes.len() == 1, String::new);
    quiet(&mut control);
    zeno::testing::flush_arrangements();
    drop(turn);

    let _turn = quiet_session();
    size_at_the_daemon(&daemon, &pane, 6);
    one_window(&daemon, &config);
    let expected = BTreeMap::from([(pane, 6)]);
    until(
        "the relaunched window to show the daemon's size",
        || sizes("window-1", &mut control) == (expected.clone(), expected.clone()),
        || format!("{expected:?}"),
    );
}

#[test]
fn an_inbound_close_and_raise_wait_for_the_shell_without_an_echo() {
    use zeno_api::{self as api, workspace_request as wire};

    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (_first, second) = two_windows(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    until_open_window(&mut control, "window-2", &second);
    quiet(&mut control);
    change(&mut control, Ask::SetOpen(ask::SetOpen { window_id: "window-2".into(), open: false }));
    let shut = |event: &event::Payload| matches!(event, event::Payload::ShutWindow(_));
    let raise = |event: &event::Payload| matches!(event, event::Payload::RaiseWindow(_));
    until("the shell to be asked to close", || window_events("window-2", shut) == 1, String::new);
    assert!(!window(&quiet(&mut control), "window-2").open);
    assert_ok(&answer(&in_window("window-2", request::Payload::CloseWindow(CloseWindow {}))));
    let closed = quiet(&mut control);
    assert!(!window(&closed, "window-2").open);
    assert_eq!(tabs_of(&closed, "window-2"), [second]);

    let focused = daemon.api().ask(api::request::Request::Workspace(api::WorkspaceRequest {
        request: Some(wire::Request::Change(wire::Change {
            guards: None,
            request: Some(wire::change::Request::WindowFocus(wire::WindowTarget {
                window: "window-2".into(),
            })),
        })),
    }));
    assert_eq!(focused.outcome(), api::Outcome::Done, "{:?}", focused.answer);
    until("the shell to reopen it", || asked_to_open("window-2"), String::new);
    assert_eq!(window_events("window-2", raise), 0);
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow {
        state_path: arrangement(&daemon, "window-2").to_string_lossy().into_owned(),
        ..Default::default()
    }))));
    until("the shell to raise it", || window_events("window-2", raise) == 1, String::new);
    let before_ack = quiet(&mut control);
    for name in ["window-1", "window-2"] {
        report_window_focus(name, true, true);
    }
    let raised = quiet(&mut control);
    assert_eq!(raised, before_ack);
    assert_eq!(raised.focused_window.as_deref(), Some("window-2"));
    assert!(window(&raised, "window-2").open);
    assert_eq!(window_events("window-2", raise), 1);
}

/// The daemon still says the window is closed as it opens again here.
#[test]
fn a_window_reopened_here_stays_open() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (_first, second) = two_windows(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    quiet(&mut control);
    assert_ok(&answer(&in_window("window-2", request::Payload::CloseWindow(CloseWindow {}))));
    let closed = quiet(&mut control);
    assert!(!window(&closed, "window-2").open);

    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow {
        state_path: arrangement(&daemon, "window-2").to_string_lossy().into_owned(),
        ..OpenWindow::default()
    }))));
    let reopened = quiet(&mut control);

    let shut = window_events("window-2", |event| matches!(event, event::Payload::ShutWindow(_)));
    assert_eq!(shut, 0, "the window was shut again as soon as it reopened");
    assert!(window(&reopened, "window-2").open, "the daemon was not told the window reopened");
    assert_eq!(tabs_of(&reopened, "window-2"), [second]);
}

#[test]
fn navigating_to_a_tab_moved_between_closed_windows_reopens_its_new_window() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (_first, moved) = two_windows(&daemon, &daemon.zeno_config());
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow {
        state_path: arrangement(&daemon, "window-3").to_string_lossy().into_owned(),
        ..OpenWindow::default()
    }))));
    let mut control = daemon.connect();
    until_workspace(&mut control, "the third window to have a tab", |workspace| {
        !tabs_of(workspace, "window-3").is_empty()
    });
    for name in ["window-2", "window-3"] {
        assert_ok(&answer(&in_window(name, request::Payload::CloseWindow(CloseWindow {}))));
    }
    until_workspace(&mut control, "both windows to be closed", |workspace| {
        !window(workspace, "window-2").open && !window(workspace, "window-3").open
    });
    quiet(&mut control);

    change(
        &mut control,
        Ask::MoveTab(ask::MoveTab {
            tab: moved.clone(),
            window_id: "window-3".into(),
            before: None,
        }),
    );
    let frames_before = frames_sent("window-1").len();
    change(
        &mut control,
        Ask::SetFrame(ask::SetFrame {
            window_id: "window-1".into(),
            frame: Some(frame(40.0, 60.0, 900.0, 700.0)),
            ..Default::default()
        }),
    );
    until(
        "the app to apply the workspace update",
        || frames_sent("window-1").len() > frames_before,
        String::new,
    );
    forget_events();
    focus_tab("window-1", &moved);
    assert!(!asked_to_open("window-2"), "navigation reopened the old window");
    assert!(asked_to_open("window-3"), "navigation did not reopen the new window");
}

/// A launch brings back the windows that were open when Zeno ended, and one of them may have
/// been closed at the daemon since.
#[test]
fn a_window_closed_at_the_daemon_while_zeno_was_not_running_is_shut_at_launch() {
    let turn = quiet_session();
    let daemon = Daemon::start_built();
    let config = daemon.zeno_config();
    let (_first, second) = two_windows(&daemon, &config);
    let mut control = daemon.connect();
    until_open_window(&mut control, "window-2", &second);
    quiet(&mut control);
    drop(turn);

    let _turn = quiet_session();
    change(&mut control, Ask::SetOpen(ask::SetOpen { window_id: "window-2".into(), open: false }));
    one_window(&daemon, &config);
    quiet(&mut control);
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow {
        state_path: arrangement(&daemon, "window-2").to_string_lossy().into_owned(),
        ..OpenWindow::default()
    }))));

    let shut = |event: &event::Payload| matches!(event, event::Payload::ShutWindow(_));
    until("the shell to be asked to shut it", || window_events("window-2", shut) == 1, String::new);
    assert_ok(&answer(&in_window("window-2", request::Payload::CloseWindow(CloseWindow {}))));
    let settled = quiet(&mut control);
    assert!(!window(&settled, "window-2").open, "the launch undid a close made at the daemon");
    assert_eq!(tabs_of(&settled, "window-2"), [second]);
}

/// A closed window whose last tab goes is forgotten here and at the daemon: reopening it could
/// only make a window with nothing of its own in it. Nor can a tab be given to it any more.
#[test]
fn a_closed_window_is_forgotten_once_its_last_tab_goes() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (first, second) = two_windows(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    close_window_two(&mut control, &second);

    close_tab(&mut control, &second);

    until_workspace(&mut control, "the daemon to forget the closed window", |workspace| {
        workspace.windows.iter().all(|window| window.window_id != "window-2")
    });
    assert_eq!(recorded(&daemon), ["window-1"]);
    let moved = answer(&in_window(
        "window-1",
        request::Payload::MoveTab(MoveTab {
            tab_id: first,
            window: "window-2".to_string(),
            ..MoveTab::default()
        }),
    ));
    assert!(matches!(moved.payload, Some(response::Payload::Failure(_))), "{moved:?}");
}

/// The same for one whose last tab went while Zeno was not running.
#[test]
fn a_closed_window_emptied_while_zeno_was_not_running_is_forgotten_at_launch() {
    let turn = quiet_session();
    let daemon = Daemon::start_built();
    let config = daemon.zeno_config();
    let (_first, second) = two_windows(&daemon, &config);
    let mut control = daemon.connect();
    close_window_two(&mut control, &second);
    drop(turn);

    let _turn = quiet_session();
    close_tab(&mut control, &second);
    one_window(&daemon, &config);

    until_workspace(&mut control, "the daemon to forget the closed window", |workspace| {
        workspace.windows.iter().all(|window| window.window_id != "window-2")
    });
    assert_eq!(recorded(&daemon), ["window-1"]);
}

/// A daemon that stops closes its tabs one at a time, and answers again before it has brought
/// them back. Its closed windows' tabs are missing in both moments and are not gone.
#[test]
fn a_closed_window_keeps_its_tabs_while_their_daemon_restarts() {
    let _turn = quiet_session();
    let mut daemon = Daemon::start_built();
    let (_first, second) = two_windows(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    close_window_two(&mut control, &second);
    let state = daemon.root().join("daemon.state.json");
    let saved = || std::fs::read_to_string(&state).unwrap_or_default();
    until("the daemon to write the tab down", || saved().contains(second.as_str()), saved);

    let stop = session(session_request::Request::Stop(session_request::Stop {}));
    assert_eq!(control.ask(stop).outcome(), daemon_proto::Outcome::Done);
    daemon.wait_for_exit();
    let hold = daemon.root().join("restore.hold");
    std::fs::write(&hold, "").expect("the harness root is writable");
    daemon.set_environment("ZENO_DAEMON_RESTORE_HOLD", hold.to_str());
    let mut control = daemon.restart_restoring();
    until(
        "the window to reach the daemon again",
        || crate::unreachable::health_of("local") == "connected",
        || crate::unreachable::health_of("local"),
    );
    // A change here has the two accounts compared while the tabs are missing.
    report_frame("window-1", rect(5.0, 6.0, 640.0, 480.0), None);
    quiet(&mut control);
    assert_eq!(recorded(&daemon), ["window-1", "window-2"], "forgotten during the restore");

    std::fs::remove_file(&hold).expect("the hold can be let go");
    until(
        "the daemon to bring its tabs back",
        || {
            let said = zeno_harness::requests::snapshot(&mut control);
            !said.restoring && said.tabs.iter().any(|tab| tab.tab == second)
        },
        String::new,
    );
    let settled = quiet(&mut control);
    assert_eq!(tabs_of(&settled, "window-2"), [second]);
    assert_eq!(recorded(&daemon), ["window-1", "window-2"]);
}

/// A machine that has yet to answer at launch may hold a closed window's tab, so the window is
/// kept until it has, and is forgotten once it has said that the tab is gone.
#[test]
fn a_closed_window_with_a_tab_on_a_machine_slow_to_answer_is_kept() {
    let turn = quiet_session();
    let (daemon, devenv) = (Daemon::start_built(), Daemon::start_built());
    let link = Arc::new(crate::respawn::Cuttable::default());
    let relay =
        zeno_harness::Relay::start(devenv.root(), devenv.socket_path(), Arc::clone(&link) as _);
    let config = daemon.zeno_config_naming("local", &[("devenv", &devenv)]);
    let direct = std::fs::read_to_string(&config).expect("the config reads back");
    let relayed = direct
        .replace(&*devenv.socket_path().to_string_lossy(), &relay.socket_path().to_string_lossy());
    assert_ne!(direct, relayed, "the config does not name the devenv's socket");
    std::fs::write(&config, relayed).expect("the config can be written");

    let (_first, second) = two_windows(&daemon, &config);
    let (mut control, mut far) = (daemon.connect(), devenv.connect());
    let remote = "t1devenv00";
    make(&mut far, create("p1devenv00", in_new_tab(remote)));
    let holds = |workspace: &WorkspaceSnapshot, name: &str| {
        tabs_of(workspace, name).iter().any(|tab| tab == remote)
    };
    let joined = until_workspace(&mut control, "a window to take the devenv's tab", |workspace| {
        holds(workspace, "window-1") || holds(workspace, "window-2")
    });
    if holds(&joined, "window-1") {
        let to_second = MoveTab {
            tab_id: remote.to_string(),
            window: "window-2".to_string(),
            ..MoveTab::default()
        };
        assert_ok(&answer(&in_window("window-1", request::Payload::MoveTab(to_second))));
    }
    close_tab(&mut control, &second);
    close_window_two(&mut control, remote);
    drop(turn);

    let _turn = quiet_session();
    link.cut(true);
    one_window(&daemon, &config);
    let unanswered = quiet(&mut control);
    assert_ne!(crate::unreachable::health_of("devenv"), "connected");
    assert_eq!(tabs_of(&unanswered, "window-2"), [remote], "forgotten before the devenv answered");
    assert_eq!(recorded(&daemon), ["window-1", "window-2"], "forgotten before the devenv answered");

    link.cut(false);
    until(
        "the window to reach the devenv",
        || crate::unreachable::health_of("devenv") == "connected",
        || crate::unreachable::health_of("devenv"),
    );
    let answered = quiet(&mut control);
    assert_eq!(tabs_of(&answered, "window-2"), [remote], "forgotten though its tab is there");
    assert_eq!(recorded(&daemon), ["window-1", "window-2"], "forgotten though its tab is there");

    close_tab(&mut far, remote);
    until(
        "the emptied window to be forgotten",
        || recorded(&daemon) == ["window-1"],
        || format!("{:?}", recorded(&daemon)),
    );
}

/// A tab moved to a window after it closed may be on a machine its row does not name. Taking that
/// machine out of the config says nothing about the tab, which is still running there.
#[test]
fn a_closed_window_with_a_tab_on_a_machine_no_longer_configured_is_kept() {
    let (daemon, devenv) = (Daemon::start_built(), Daemon::start_built());
    let (mut control, mut far) = (daemon.connect(), devenv.connect());
    let remote = "t1devenv00";
    let turn = quiet_session();
    let (_first, second) = two_windows(&daemon, &daemon.zeno_config());
    close_window_two(&mut control, &second);
    drop(turn);

    let turn = quiet_session();
    one_window(&daemon, &daemon.zeno_config_naming("local", &[("devenv", &devenv)]));
    make(&mut far, create("p1devenv00", in_new_tab(remote)));
    until_workspace(&mut control, "the open window to take the devenv's tab", |workspace| {
        tabs_of(workspace, "window-1").iter().any(|tab| tab == remote)
    });
    let to_second = MoveTab {
        tab_id: remote.to_string(),
        window: "window-2".to_string(),
        ..MoveTab::default()
    };
    assert_ok(&answer(&in_window("window-1", request::Payload::MoveTab(to_second))));
    close_tab(&mut control, &second);
    until_workspace(&mut control, "the closed window to hold the devenv's tab", |workspace| {
        tabs_of(workspace, "window-2").iter().any(|tab| tab == remote)
    });
    quiet(&mut control);
    drop(turn);

    let _turn = quiet_session();
    one_window(&daemon, &daemon.zeno_config());
    let settled = quiet(&mut control);
    assert!(
        tabs_of(&settled, "window-2").iter().any(|tab| tab == remote),
        "forgotten: {settled:?}"
    );
    assert_eq!(recorded(&daemon), ["window-1", "window-2"]);
}

/// The daemon gives a new window the lowest free name, which may be a forgotten one's.
#[test]
fn a_window_made_at_the_daemon_with_a_forgotten_windows_name_is_opened_here() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (first, second) = two_windows(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    close_window_two(&mut control, &second);
    close_tab(&mut control, &second);
    until_workspace(&mut control, "the daemon to forget the closed window", |workspace| {
        workspace.windows.iter().all(|window| window.window_id != "window-2")
    });
    forget_events();

    change(&mut control, Ask::PutWindow(ask::PutWindow { window: Some(bare("window-2", true)) }));

    until("the shell to be asked for the new window", || asked_to_open("window-2"), String::new);
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow {
        state_path: arrangement(&daemon, "window-2").to_string_lossy().into_owned(),
        ..OpenWindow::default()
    }))));
    let own = |workspace: &WorkspaceSnapshot| {
        window(workspace, "window-2").open
            && tabs_of(workspace, "window-2").iter().any(|tab| *tab != first && *tab != second)
    };
    until_workspace(&mut control, "the new window to have a tab of its own", own);
    let settled = quiet(&mut control);
    assert!(own(&settled), "{settled:?}");
    assert_eq!(tabs_of(&settled, "window-1"), [first]);
}

/// Closes `window-2`, and waits until the daemon holds it closed on `tab` alone.
fn close_window_two(control: &mut Control, tab: &str) {
    until_open_window(control, "window-2", tab);
    quiet(control);
    assert_ok(&answer(&in_window("window-2", request::Payload::CloseWindow(CloseWindow {}))));
    until_workspace(control, "the window to be closed", |workspace| {
        !window(workspace, "window-2").open
    });
    assert_eq!(tabs_of(&quiet(control), "window-2"), [tab.to_string()]);
}

fn close_tab(control: &mut Control, tab: &str) {
    let close = daemon_proto::tab_request::Close { tab: tab.to_string() };
    let close = daemon_proto::TabRequest {
        request: Some(daemon_proto::tab_request::Request::Close(close)),
    };
    let asked = control.ask(daemon_proto::request::Service::Tab(close));
    assert_eq!(asked.outcome(), daemon_proto::Outcome::Done, "{}", asked.answer.reason);
}

/// The record of which window holds each tab, as the next launch would read it.
fn holders(daemon: &Daemon) -> Holders {
    let text = std::fs::read_to_string(daemon.root().join("holding/tabs.toml"));
    from_toml(&text.unwrap_or_default()).expect("the record reads back")
}

/// The windows in that record.
fn recorded(daemon: &Daemon) -> Vec<String> {
    holders(daemon).windows().map(|window| window.name.to_string()).collect()
}

pub(crate) fn window_events(window: &str, is: impl Fn(&event::Payload) -> bool) -> usize {
    EVENTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|event| event.window == window && event.payload.as_ref().is_some_and(&is))
        .count()
}

#[test]
fn local_focus_supersedes_an_unacknowledged_workspace_raise() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (_first, second) = two_windows(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    until_open_window(&mut control, "window-2", &second);
    quiet(&mut control);
    change(&mut control, Ask::FocusWindow(ask::FocusWindow { window_id: "window-2".into() }));
    let raises = |event: &event::Payload| matches!(event, event::Payload::RaiseWindow(_));
    until("the shell to receive a raise", || window_events("window-2", raises) == 1, String::new);

    report_window_focus("window-1", true, false);
    let selected = until_workspace(&mut control, "focus to follow the user's window", |state| {
        state.focused_window.as_deref() == Some("window-1")
    });
    report_window_focus("window-2", true, true);
    assert_eq!(quiet(&mut control), selected);
}

#[test]
fn an_echo_of_window_focus_leaves_the_app_in_the_background() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (relay, gate) = daemon.holding_requests_where(|request| {
        matches!(&request.service,
            Some(daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
                request: Some(session_request::Request::Workspace(asked)),
            })) if matches!(asked.ask, Some(Ask::FocusWindow(_))))
    });
    two_windows(&daemon, &relay.zeno_config());
    let mut control = daemon.connect();
    quiet(&mut control);
    report_window_focus("window-2", true, false);
    until("the relay to hold the focus report", || gate.held() > 0, String::new);

    report_window_focus("window-2", false, false);
    gate.release_all();
    until_workspace(&mut control, "the daemon to record the focus report", |state| {
        state.focused_window.as_deref() == Some("window-2")
    });
    quiet(&mut control);
    assert_eq!(
        window_events("window-2", |event| matches!(event, event::Payload::RaiseWindow(_))),
        0
    );
}

fn report_window_focus(window: &str, focused: bool, by_workspace: bool) {
    assert_ok(&answer(&in_window(
        window,
        request::Payload::WindowFocus(zeno::proto::WindowFocus { focused, by_workspace }),
    )));
}

#[test]
fn a_dropped_tab_reorder_matches_the_cli_tab_reorder_verb() {
    use zeno_api::{self as api, workspace_request as api_wire};

    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (first, _second) = two_windows(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();

    assert_ok(&answer(&in_window("window-1", request::Payload::CreateTab(CreateTab::default()))));
    until("window-1 to list two tabs", || listed("window-1").len() == 2, String::new);
    let second = listed("window-1").into_iter().find(|tab| tab != &first).expect("second tab");

    assert_ok(&answer(&in_window("window-1", request::Payload::CreateTab(CreateTab::default()))));
    until("window-1 to list three tabs", || listed("window-1").len() == 3, String::new);
    let third = listed("window-1")
        .into_iter()
        .find(|tab| tab != &first && tab != &second)
        .expect("third tab");
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::FocusTab(FocusTab { tab_id: first.clone(), ..FocusTab::default() }),
    )));
    until_workspace(&mut control, "window-1 to hold three tabs in order", |workspace| {
        tabs_of(workspace, "window-1") == [first.clone(), second.clone(), third.clone()]
    });

    // Drop `third` before `first` within `window-1`: immediate roster change, showing unchanged.
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::MoveTab(MoveTab {
            tab_id: third.clone(),
            window: String::new(),
            before: first.clone(),
            after: String::new(),
        }),
    )));
    let drop_before = listed("window-1");
    assert_eq!(drop_before, [third.clone(), first.clone(), second.clone()]);
    assert_eq!(showing_in("window-1").as_deref(), Some(first.as_str()));
    until_workspace(&mut control, "daemon to record drop-before order", |workspace| {
        tabs_of(workspace, "window-1") == drop_before
    });

    // Drop `third` after `second` within `window-1`: returns to [first, second, third].
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::MoveTab(MoveTab {
            tab_id: third.clone(),
            window: String::new(),
            before: String::new(),
            after: second.clone(),
        }),
    )));
    let drop_after = listed("window-1");
    assert_eq!(drop_after, [first.clone(), second.clone(), third.clone()]);
    until_workspace(&mut control, "daemon to record drop-after order", |workspace| {
        tabs_of(workspace, "window-1") == drop_after
    });

    // Run the CLI `tab.reorder` verb with the exact same `--before` and `--after` arguments and
    // verify both paths produce the same order.
    let cli_before = daemon.api().ask(api::request::Request::Workspace(api::WorkspaceRequest {
        request: Some(api_wire::Request::Change(api_wire::Change {
            guards: None,
            request: Some(api_wire::change::Request::TabReorder(api_wire::TabReorder {
                tab: third.clone(),
                window: Some("window-1".into()),
                before: Some(first.clone()),
                after: None,
                index: None,
            })),
        })),
    }));
    assert_eq!(cli_before.outcome(), api::Outcome::Done, "{:?}", cli_before.answer);
    until("window-1 to match cli --before", || listed("window-1") == drop_before, String::new);

    let cli_after = daemon.api().ask(api::request::Request::Workspace(api::WorkspaceRequest {
        request: Some(api_wire::Request::Change(api_wire::Change {
            guards: None,
            request: Some(api_wire::change::Request::TabReorder(api_wire::TabReorder {
                tab: third.clone(),
                window: Some("window-1".into()),
                before: None,
                after: Some(second.clone()),
                index: None,
            })),
        })),
    }));
    assert_eq!(cli_after.outcome(), api::Outcome::Done, "{:?}", cli_after.answer);
    until("window-1 to match cli --after", || listed("window-1") == drop_after, String::new);
}

/// The daemon goes on listing its tabs in the order they were made, so only the window and the
/// workspace know the order somebody put them in.
fn reordered_tabs_keep_their_order_when(the_daemon_goes_and_returns: impl FnOnce(&mut Daemon)) {
    let _turn = quiet_session();
    let mut daemon = Daemon::start_built();
    let first = one_window(&daemon, &daemon.zeno_config());
    for count in 2..=3 {
        let create = request::Payload::CreateTab(CreateTab::default());
        assert_ok(&answer(&in_window("window-1", create)));
        until("the window to list the new tab", || listed("window-1").len() == count, String::new);
    }
    let made = listed("window-1");
    let reordered = [made[2].clone(), made[0].clone(), made[1].clone()];
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::MoveTab(MoveTab {
            tab_id: made[2].clone(),
            before: first,
            ..MoveTab::default()
        }),
    )));
    let mut control = daemon.connect();
    until_workspace(&mut control, "the daemon to record the new order", |workspace| {
        tabs_of(workspace, "window-1") == reordered
    });
    quiet(&mut control);
    let state = daemon.root().join("daemon.state.json");
    let saved = || std::fs::read_to_string(&state).unwrap_or_default();
    until(
        "the daemon to write every tab down",
        || made.iter().all(|tab| saved().contains(tab.as_str())),
        saved,
    );

    drop(control);
    forget_events();
    the_daemon_goes_and_returns(&mut daemon);

    // A window goes on listing a daemon's tabs while it is away.
    until("the window to follow the daemon again", reconnected, String::new);
    until("the window to list its tabs again", || listed("window-1").len() == 3, String::new);
    let settled = quiet(&mut daemon.connect());
    assert_eq!(listed("window-1"), reordered, "the window's order");
    assert_eq!(tabs_of(&settled, "window-1"), reordered, "the daemon's order");
}

#[test]
fn reordered_tabs_keep_their_order_when_the_daemon_restarts() {
    reordered_tabs_keep_their_order_when(|daemon| {
        let stop = session(session_request::Request::Stop(session_request::Stop {}));
        assert_eq!(daemon.connect().ask(stop).outcome(), daemon_proto::Outcome::Done);
        daemon.wait_for_exit();
        until("the window to lose its tabs", || listed("window-1").is_empty(), String::new);
        daemon.restart();
    });
}

#[test]
fn reordered_tabs_keep_their_order_when_the_daemon_is_killed() {
    reordered_tabs_keep_their_order_when(|daemon| {
        daemon.kill();
        daemon.restart();
    });
}

#[test]
fn reordered_tabs_keep_their_order_when_another_daemon_takes_over() {
    reordered_tabs_keep_their_order_when(|daemon| {
        let handed = daemon.replace(None);
        assert_eq!(handed.outcome(), daemon_proto::Outcome::Done, "{handed:?}");
    });
}

/// A daemon that died answers again before it has brought its tabs back. The window cannot list
/// them in that moment, and the daemon goes on recording that the window holds them.
#[test]
fn an_open_window_keeps_its_tabs_at_a_daemon_still_bringing_them_back() {
    let _turn = quiet_session();
    let mut daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config());
    assert_ok(&answer(&in_window("window-1", request::Payload::CreateTab(CreateTab::default()))));
    until("the window to list the new tab", || listed("window-1").len() == 2, String::new);
    let tabs = listed("window-1");
    let mut control = daemon.connect();
    until_workspace(&mut control, "the daemon to record both tabs", |workspace| {
        tabs_of(workspace, "window-1") == tabs
    });
    let shown = showing(&quiet(&mut control), "window-1");
    assert_eq!(shown, showing_in("window-1"));
    let state = daemon.root().join("daemon.state.json");
    let saved = || std::fs::read_to_string(&state).unwrap_or_default();
    until(
        "the daemon to write both tabs down",
        || tabs.iter().all(|tab| saved().contains(tab.as_str())),
        saved,
    );

    drop(control);
    forget_events();
    daemon.kill();
    let hold = daemon.root().join("restore.hold");
    std::fs::write(&hold, "").expect("the harness root is writable");
    daemon.set_environment("ZENO_DAEMON_RESTORE_HOLD", hold.to_str());
    let mut control = daemon.restart_restoring();
    until("the window to reach the daemon again", reconnected, String::new);
    until("the window to list no tab", || listed("window-1").is_empty(), String::new);
    // A change here has the two accounts compared while the tabs are missing.
    report_frame("window-1", rect(5.0, 6.0, 640.0, 480.0), None);
    until_workspace(&mut control, "the daemon to record the new frame", |workspace| {
        frame_of(workspace, "window-1") == Some(frame(5.0, 6.0, 640.0, 480.0))
    });
    let during = quiet(&mut control);
    assert_eq!(tabs_of(&during, "window-1"), tabs, "the daemon's tabs during the restore");
    assert_eq!(showing(&during, "window-1"), shown, "the daemon's shown tab during the restore");

    std::fs::remove_file(&hold).expect("the hold can be let go");
    until("the window to list its tabs again", || listed("window-1") == tabs, String::new);
    let settled = quiet(&mut control);
    assert_eq!(tabs_of(&settled, "window-1"), tabs, "the daemon's tabs after the restore");
    assert_eq!(showing(&settled, "window-1"), shown, "the daemon's shown tab after the restore");
    assert_eq!(showing_in("window-1"), shown, "the window's shown tab");
}

#[test]
fn a_tab_dropped_from_another_window_lands_at_the_requested_position() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (first, other) = two_windows(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();

    assert_ok(&answer(&in_window("window-1", request::Payload::CreateTab(CreateTab::default()))));
    until("window-1 to list two tabs", || listed("window-1").len() == 2, String::new);
    let second = listed("window-1").into_iter().find(|tab| tab != &first).expect("second tab");
    until_workspace(&mut control, "both windows settled", |workspace| {
        tabs_of(workspace, "window-1") == [first.clone(), second.clone()]
            && tabs_of(workspace, "window-2") == [other.clone()]
    });

    // Drop `other` from `window-2` into `window-1` before `second`.
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::MoveTab(MoveTab {
            tab_id: other.clone(),
            window: String::new(),
            before: second.clone(),
            after: String::new(),
        }),
    )));
    assert_eq!(listed("window-1"), [first.clone(), other.clone(), second.clone()]);
    assert_eq!(showing_in("window-1").as_deref(), Some(other.as_str()));
    until_workspace(&mut control, "daemon to record cross-window placed drop", |workspace| {
        tabs_of(workspace, "window-1") == [first.clone(), other.clone(), second.clone()]
            && tabs_of(workspace, "window-2").is_empty()
    });
}

#[test]
fn a_tab_reorder_refusal_restores_the_order_and_emits_a_refusal_event() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (relay, gate) = daemon.holding_requests_where(|request| {
        matches!(&request.service,
            Some(daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
                request: Some(session_request::Request::Workspace(asked)),
            })) if matches!(asked.ask, Some(Ask::MoveTab(_))))
    });
    let (first, _other) = two_windows(&daemon, &relay.zeno_config());
    let mut control = daemon.connect();

    assert_ok(&answer(&in_window("window-1", request::Payload::CreateTab(CreateTab::default()))));
    until("window-1 to list two tabs", || listed("window-1").len() == 2, String::new);
    let second = listed("window-1").into_iter().find(|tab| tab != &first).expect("second tab");
    assert_ok(&answer(&in_window("window-1", request::Payload::CreateTab(CreateTab::default()))));
    until("window-1 to list three tabs", || listed("window-1").len() == 3, String::new);
    let third = listed("window-1")
        .into_iter()
        .find(|tab| tab != &first && tab != &second)
        .expect("third tab");
    until_workspace(&mut control, "window-1 to hold three tabs", |workspace| {
        tabs_of(workspace, "window-1") == [first.clone(), second.clone(), third.clone()]
    });

    // Synchronous refusals: both anchors set, or missing anchor.
    let both = answer(&in_window(
        "window-1",
        request::Payload::MoveTab(MoveTab {
            tab_id: second.clone(),
            window: String::new(),
            before: first.clone(),
            after: first.clone(),
        }),
    ));
    assert!(matches!(both.payload, Some(response::Payload::Failure(_))), "{both:?}");
    let missing = answer(&in_window(
        "window-1",
        request::Payload::MoveTab(MoveTab {
            tab_id: second.clone(),
            window: String::new(),
            before: "no-such-tab".into(),
            after: String::new(),
        }),
    ));
    assert!(matches!(missing.payload, Some(response::Payload::Failure(_))), "{missing:?}");

    // Asynchronous daemon refusal: drag the last tab `third` to the top (`before: first`), which
    // queues one `MoveTab { tab: third, window_id: "window-1", before: Some(first) }`. Move `first`
    // to `window-2` on the daemon before the held request arrives, so the daemon refuses it with
    // BeforeNotInWindow, emits one refusal event, and restores `third` after `second`.
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::MoveTab(MoveTab {
            tab_id: third.clone(),
            window: String::new(),
            before: first.clone(),
            after: String::new(),
        }),
    )));
    assert_eq!(listed("window-1"), [third.clone(), first.clone(), second.clone()]);
    until("the relay to hold the MoveTab request", || gate.held() > 0, String::new);

    change(
        &mut control,
        Ask::MoveTab(ask::MoveTab {
            tab: first.clone(),
            window_id: "window-2".into(),
            before: None,
        }),
    );
    gate.release_all();

    until(
        "the shell to receive WorkspaceChangeRefused for window-1",
        || {
            window_events("window-1", |event| {
                matches!(
                    event,
                    event::Payload::WorkspaceChangeRefused(refused)
                        if refused.request == "move_tab" && !refused.reason.is_empty()
                )
            }) == 1
        },
        String::new,
    );
    until(
        "window-1 to restore second before third",
        || listed("window-1") == [second.clone(), third.clone()],
        String::new,
    );
    assert_eq!(
        window_events("window-1", |event| {
            matches!(event, event::Payload::WorkspaceChangeRefused(_))
        }),
        1
    );
}

#[test]
fn an_unanchored_move_tab_to_this_window_keeps_order_and_focuses_the_tab() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (first, _other) = two_windows(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();

    assert_ok(&answer(&in_window("window-1", request::Payload::CreateTab(CreateTab::default()))));
    until("window-1 to list two tabs", || listed("window-1").len() == 2, String::new);
    let second = listed("window-1").into_iter().find(|tab| tab != &first).expect("second tab");
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::FocusTab(FocusTab { tab_id: second.clone(), ..FocusTab::default() }),
    )));
    until_workspace(&mut control, "window-1 settled showing second", |workspace| {
        tabs_of(workspace, "window-1") == [first.clone(), second.clone()]
    });
    assert_eq!(showing_in("window-1").as_deref(), Some(second.as_str()));

    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::MoveTab(MoveTab {
            tab_id: first.clone(),
            window: String::new(),
            before: String::new(),
            after: String::new(),
        }),
    )));
    assert_eq!(listed("window-1"), [first.clone(), second.clone()]);
    assert_eq!(showing_in("window-1").as_deref(), Some(first.as_str()));
}
