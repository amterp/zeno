//! A program's `core.` action, asked of a real daemon through its API and run by the window
//! attached to it, the way `zeno action run` runs one: the window answers what it did, leaving
//! the keyboard where it was unless the action itself must move it (as `core.zoom` does so the
//! zoomed tab fills with the pane named).

use prost::Message;
use zeno::proto::{
    FocusPane, OpenWindow, ReadWindow, Request, Response, ShowConversation, Startup, request,
    response,
};
use zeno::testing::assert_ok;
use zeno_harness::requests::{create, in_new_tab, make};
use zeno_harness::{Daemon, until};

#[test]
fn a_programs_pane_actions_run_in_the_window_and_zoom_moves_the_keyboard() {
    let _turn = zeno::testing::fresh_session();
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let daemon = Daemon::start_held();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    assert_ok(&dispatch(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&dispatch(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the window to show p1 with the keyboard on it",
        || keyboard_and_panes().is_some_and(|(keyboard, panes)| keyboard == "p1" && panes == 1),
        || format!("it shows {:?}", keyboard_and_panes()),
    );

    let ran = run(&daemon, "core.split_right", "p1");
    assert_eq!(ran.outcome(), zeno_api::Outcome::Done, "{:?}", ran.answer);
    until(
        "the split to show in the window, with the keyboard still on p1",
        || keyboard_and_panes().is_some_and(|(keyboard, panes)| keyboard == "p1" && panes == 2),
        || format!("it shows {:?}", keyboard_and_panes()),
    );

    // The answer names the pane the split made, by callsign, as `zeno action run` prints it.
    let made = keyboard_and_panes_named()
        .and_then(|(_, panes)| panes.into_iter().find(|pane| pane != "p1"))
        .expect("the split made a second pane");
    let Some(zeno_api::answer::Detail::PluginActionOutcome(outcome)) = &ran.answer.detail else {
        panic!("the split answered no outcome: {:?}", ran.answer);
    };
    assert_eq!(Some(outcome.stdout.clone()), callsign(&daemon, &made));

    // Zooming the other pane moves the keyboard to it first so the zoomed tab fills with it.
    let zoomed = run(&daemon, "core.zoom", &made);
    assert_eq!(zoomed.outcome(), zeno_api::Outcome::Done, "{:?}", zoomed.answer);
    until(
        "the daemon to zoom the other pane",
        || daemon_zoomed(&daemon) == Some(made.clone()),
        || format!("it zoomed {:?}", daemon_zoomed(&daemon)),
    );
    assert_eq!(keyboard_and_panes().map(|(keyboard, _)| keyboard), Some(made));
}

#[test]
fn close_conversation_finds_a_pane_on_an_inactive_tab() {
    let _turn = zeno::testing::fresh_session();
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", in_new_tab("t2")));
    crate::group_messages::group_of_three(&mut control);
    assert_ok(&dispatch(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&dispatch(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the window to show p1 with the keyboard on it",
        || keyboard_and_panes().is_some_and(|(keyboard, panes)| keyboard == "p1" && panes == 1),
        || format!("it shows {:?}", keyboard_and_panes()),
    );

    let shown = dispatch(request::Payload::ShowConversation(ShowConversation {
        group: "g".to_string(),
        ..ShowConversation::default()
    }));
    let Some(response::Payload::Opened(opened)) = shown.payload else {
        panic!("showing the conversation answered {shown:?}");
    };
    let conv_pane = opened.pane_id;
    until(
        "the conversation pane to appear in tab 1",
        || {
            keyboard_and_panes_named()
                .is_some_and(|(_, panes)| panes.iter().any(|pane| pane == &conv_pane))
        },
        || format!("it shows {:?}", keyboard_and_panes_named()),
    );

    // Switch to the second tab so the conversation pane is on an inactive tab.
    assert_ok(&dispatch(request::Payload::FocusPane(FocusPane {
        pane_id: "p2".to_string(),
        ..FocusPane::default()
    })));
    until(
        "the window to switch to tab 2",
        || keyboard_and_panes_named().is_some_and(|(keyboard, _)| keyboard == "p2"),
        || format!("it still shows {:?}", keyboard_and_panes_named()),
    );

    let closed = run(&daemon, "core.close_conversation", &conv_pane);
    assert_eq!(closed.outcome(), zeno_api::Outcome::Done, "{:?}", closed.answer);
    until(
        "the conversation pane to close on the daemon",
        || {
            snapshot(&daemon)
                .is_some_and(|snap| !snap.panes.iter().any(|pane| pane.pane == conv_pane))
        },
        || format!("panes still open: {:?}", snapshot(&daemon).map(|snap| snap.panes.len())),
    );
}

/// Closing or hiding a tab ends or puts away every agent in it, so the tab is the one that holds
/// the pane named, and never the one on screen in its place.
#[test]
fn closing_or_hiding_a_tab_about_a_pane_leaves_the_tab_on_screen_alone() {
    let _turn = zeno::testing::fresh_session();
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", in_new_tab("t2")));
    make(&mut control, create("p3", in_new_tab("t3")));
    assert_ok(&dispatch(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&dispatch(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the window to show p1 with the keyboard on it",
        || keyboard_and_panes().is_some_and(|(keyboard, panes)| keyboard == "p1" && panes == 1),
        || format!("it shows {:?}", keyboard_and_panes()),
    );
    let tabs = || -> Vec<(String, bool)> {
        let tabs = snapshot(&daemon).expect("a snapshot").tabs;
        tabs.into_iter().map(|tab| (tab.tab, tab.hidden)).collect()
    };

    for action in ["core.close_tab", "core.hide_tab"] {
        let refused = run(&daemon, action, "nobody");
        assert_ne!(refused.outcome(), zeno_api::Outcome::Done, "{action}: {:?}", refused.answer);
    }
    assert_eq!(tabs().len(), 3, "a pane nobody holds closed a tab");

    let named = callsign(&daemon, "p2").expect("p2's callsign");
    let closed = run(&daemon, "core.close_tab", &named);
    assert_eq!(closed.outcome(), zeno_api::Outcome::Done, "{:?}", closed.answer);
    until("a tab to close", || tabs().len() == 2, || format!("{:?}", tabs()));
    let hidden = run(&daemon, "core.hide_tab", "p3");
    assert_eq!(hidden.outcome(), zeno_api::Outcome::Done, "{:?}", hidden.answer);
    let left = [("t1".to_string(), false), ("t3".to_string(), true)];
    until("the other tab to be hidden", || tabs() == left, || format!("{:?}", tabs()));
}

fn daemon_zoomed(daemon: &Daemon) -> Option<String> {
    snapshot(daemon)?.tabs.into_iter().find_map(|tab| tab.zoomed)
}

fn callsign(daemon: &Daemon, pane: &str) -> Option<String> {
    snapshot(daemon)?.panes.into_iter().find(|held| held.pane == pane)?.callsign
}

fn snapshot(daemon: &Daemon) -> Option<zeno_daemon_proto::Snapshot> {
    let snapshot = daemon.connect().ask(zeno_harness::requests::snapshot_request());
    let Some(zeno_daemon_proto::answer::Detail::Snapshot(snapshot)) = snapshot.answer.detail else {
        return None;
    };
    Some(snapshot)
}

fn run(daemon: &Daemon, action: &str, pane: &str) -> zeno_harness::ApiAsked {
    daemon.api().ask(zeno_api::request::Request::Plugin(zeno_api::PluginRequest {
        request: Some(zeno_api::plugin_request::Request::RunAction(zeno_api::RunPluginAction {
            action: action.to_string(),
            args_json: String::new(),
            pane: Some(pane.to_string()),
            caller_pane: None,
        })),
    }))
}

fn keyboard_and_panes_named() -> Option<(String, Vec<String>)> {
    let Some(response::Payload::Window(window)) =
        dispatch(request::Payload::ReadWindow(ReadWindow::default())).payload
    else {
        return None;
    };
    let view = window.view?;
    let keyboard = crate::view::keyboard_pane(&view)?;
    Some((keyboard, crate::view::panes(&view).iter().map(|pane| pane.pane_id.clone()).collect()))
}

/// The pane the keyboard is on and how many panes the tab in front shows.
fn keyboard_and_panes() -> Option<(String, usize)> {
    let Some(response::Payload::Window(window)) =
        dispatch(request::Payload::ReadWindow(ReadWindow::default())).payload
    else {
        return None;
    };
    let view = window.view?;
    let keyboard = crate::view::keyboard_pane(&view)?;
    Some((keyboard, crate::view::panes(&view).len()))
}

fn dispatch(payload: request::Payload) -> Response {
    let reply = zeno::dispatch(&Request::new(payload).encode_to_vec());
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}
