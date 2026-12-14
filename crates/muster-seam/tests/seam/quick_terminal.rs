use muster::proto::{
    CloseWindow, FocusPane, OpenWindow, ReadWindow, ReloadConfig, Request, Response, RunAction,
    SetQuickTerminal, ShowPane, Startup, Window, request, response,
};
use muster::testing::assert_ok;
use muster_harness::requests::{create, in_new_tab, make, snapshot, until_text};
use muster_harness::{Daemon, until};
use prost::Message;

fn answer(payload: request::Payload) -> Response {
    Response::decode(muster::dispatch(&Request::new(payload).encode_to_vec()).as_slice()).unwrap()
}

fn window() -> Window {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => window,
        other => panic!("expected a window, got {other:?}"),
    }
}

fn toggle() {
    let request = Request::new(request::Payload::RunAction(RunAction {
        action: "core.toggle_quick_terminal".to_string(),
        ..RunAction::default()
    }));
    let reply = muster::dispatch_from_socket(&request.encode_to_vec());
    assert_ok(&Response::decode(reply.as_slice()).unwrap());
}

#[test]
fn the_quick_terminal_is_a_separate_local_pane_and_only_opted_in_rosters_list_it() {
    let _turn = muster::testing::fresh_session();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let config = daemon.muster_config();
    let old_settings = std::fs::read_to_string(&config).unwrap();
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the workspace pane to take the keyboard",
        || window().view.is_some_and(|view| view.keyboard_pane_id == "p1"),
        (),
    );
    assert!(window().quick_terminal.is_none());

    toggle();
    let shown = window();
    let quick = shown.quick_terminal.unwrap();
    assert!(quick.visible);
    assert!(!quick.callsign.is_empty());
    assert_eq!(shown.view.unwrap().keyboard_pane_id, "p1");
    let roster = shown.roster.unwrap();
    assert_eq!(roster.tabs.len(), 1);
    assert!(roster.hidden.is_empty() && roster.quick_terminal.is_none());

    daemon.type_into(&quick.pane_id, "quick_terminal_test=kept; echo ready-$((7*6))");
    until_text(&mut control, &quick.pane_id, "ready-42");
    toggle();
    let hidden = window().quick_terminal.unwrap();
    assert_eq!(quick.pane_id, hidden.pane_id);
    assert!(!hidden.visible);
    let refused = answer(request::Payload::ShowPane(ShowPane {
        pane_id: quick.callsign.clone(),
        ..ShowPane::default()
    }));
    assert!(matches!(refused.payload, Some(response::Payload::Failure(_))));
    assert_eq!(snapshot(&mut control).panes.len(), 2);

    let opted_in = format!("{old_settings}\n[quick_terminal]\nshow_in_agent_list = true\n");
    std::fs::write(&config, opted_in).unwrap();
    assert_ok(&answer(request::Payload::ReloadConfig(ReloadConfig {})));
    let row = window().roster.unwrap().quick_terminal.unwrap();
    assert_eq!(row.pane_id, quick.pane_id);
    assert_eq!(row.place, 0);
    assert!(!row.on_screen);

    assert_ok(&answer(request::Payload::SetQuickTerminal(SetQuickTerminal {
        visible: Some(true),
        ..SetQuickTerminal::default()
    })));
    assert!(window().roster.unwrap().quick_terminal.unwrap().on_screen);
    daemon.type_into(&quick.pane_id, "echo shown-$quick_terminal_test");
    until_text(&mut control, &quick.pane_id, "shown-kept");
    assert_eq!(window().view.unwrap().keyboard_pane_id, "p1");

    assert_ok(&answer(request::Payload::CloseWindow(CloseWindow {})));
    toggle();
    assert!(!window().quick_terminal.unwrap().visible);
    toggle();
    assert_eq!(window().quick_terminal.unwrap().pane_id, quick.pane_id);
}

#[test]
fn the_quick_terminal_uses_the_workstation_even_when_another_daemon_has_focus() {
    let _turn = muster::testing::fresh_session();
    let workstation = Daemon::start_built();
    let other = Daemon::start_built();
    make(&mut workstation.connect(), create("p1", in_new_tab("t1")));
    make(&mut other.connect(), create("p2", in_new_tab("t2")));
    let config = workstation.muster_config_naming("workstation", &[("other", &other)]);
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until("both daemons to report their panes", || window().panes.len() == 2, ());
    assert_ok(&answer(request::Payload::FocusPane(FocusPane {
        pane_id: "p2".to_string(),
        daemon_id: "other".to_string(),
    })));
    toggle();
    let shown = window();
    assert_eq!(shown.quick_terminal.unwrap().daemon_id, "workstation");
    assert_eq!(shown.view.unwrap().keyboard_pane_id, "p2");
    assert_eq!(snapshot(&mut other.connect()).panes.len(), 1);
}
