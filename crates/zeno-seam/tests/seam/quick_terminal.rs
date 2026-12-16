use std::sync::atomic::{AtomicU64, Ordering};

use prost::Message;
use zeno::proto::{
    CloseWindow, Event, FocusPane, KeyDown, KeyEvent, OpenWindow, QuickTerminalInput, ReadWindow,
    ReloadConfig, Request, Response, RunAction, SetQuickTerminal, ShowPane, Startup,
    TerminalLinkClick, Window, event, quick_terminal_input::Input, request, response,
    terminal_link_click,
};
use zeno::testing::assert_ok;
use zeno_harness::requests::{create, in_new_tab, make, snapshot, until_text};
use zeno_harness::{Daemon, until};

static PRESENTATION: AtomicU64 = AtomicU64::new(0);

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: The core keeps the event bytes alive for the duration of this callback.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    if let Some(event::Payload::QuickTerminalChanged(changed)) =
        Event::decode(bytes).unwrap().payload
        && changed.visible
    {
        PRESENTATION.store(changed.presentation, Ordering::Relaxed);
    }
}

fn input(presentation: u64, input: Input) -> request::Payload {
    request::Payload::QuickTerminalInput(QuickTerminalInput { presentation, input: Some(input) })
}

fn answer(payload: request::Payload) -> Response {
    Response::decode(zeno::dispatch(&Request::new(payload).encode_to_vec()).as_slice()).unwrap()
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
    let reply = zeno::dispatch_from_socket(&request.encode_to_vec());
    assert_ok(&Response::decode(reply.as_slice()).unwrap());
}

#[test]
fn the_quick_terminal_is_a_separate_local_pane_and_only_opted_in_rosters_list_it() {
    let _turn = zeno::testing::fresh_session();
    PRESENTATION.store(0, Ordering::Relaxed);
    zeno::ffi::zeno_set_event_callback(Some(note));
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let config = daemon.zeno_config();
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

    let presentation = PRESENTATION.load(Ordering::Relaxed);
    assert_ne!(presentation, 0);
    let command = "quick_terminal_test=kept; echo ready-$((7*6))";
    let pasted = input(presentation, Input::Paste(command.to_string()));
    let encoded = Request::new(pasted.clone()).encode_to_vec();
    let refused = zeno::dispatch_from_socket(&encoded);
    assert!(matches!(
        Response::decode(refused.as_slice()).unwrap().payload,
        Some(response::Payload::Failure(_))
    ));
    assert_ok(&answer(pasted));
    let enter = answer(input(
        presentation,
        Input::KeyDown(KeyDown {
            key: Some(KeyEvent {
                action: "press".to_string(),
                key: "Enter".to_string(),
                ..KeyEvent::default()
            }),
            ..KeyDown::default()
        }),
    ));
    assert!(matches!(
        enter.payload,
        Some(response::Payload::KeyHandled(handled)) if handled.to_pane
    ));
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

    let opted_in = format!("{old_settings}\n[quick_terminal]\nshow_in_sidebar = true\n");
    std::fs::write(&config, opted_in).unwrap();
    assert_ok(&answer(request::Payload::ReloadConfig(ReloadConfig::default())));
    let row = window().roster.unwrap().quick_terminal.unwrap();
    assert_eq!(row.pane_id, quick.pane_id);
    assert_eq!(row.place, 0);
    assert!(!row.on_screen);

    assert_ok(&answer(request::Payload::SetQuickTerminal(SetQuickTerminal {
        visible: Some(true),
        ..SetQuickTerminal::default()
    })));
    assert!(window().roster.unwrap().quick_terminal.unwrap().on_screen);
    let stale = answer(input(presentation, Input::Text("stale".to_string())));
    assert!(matches!(stale.payload, Some(response::Payload::Failure(_))));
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
    let _turn = zeno::testing::fresh_session();
    let workstation = Daemon::start_built();
    let other = Daemon::start_built();
    make(&mut workstation.connect(), create("p1", in_new_tab("t1")));
    make(&mut other.connect(), create("p2", in_new_tab("t2")));
    let config = workstation.zeno_config_naming("workstation", &[("other", &other)]);
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until("both daemons to report their panes", || window().panes.len() == 2, ());
    assert_ok(&answer(request::Payload::FocusPane(FocusPane {
        pane_id: "p2".to_string(),
        daemon_id: "other".to_string(),
        without_waiting: false,
    })));
    toggle();
    let shown = window();
    assert_eq!(shown.quick_terminal.unwrap().daemon_id, "workstation");
    assert_eq!(shown.view.unwrap().keyboard_pane_id, "p2");
    assert_eq!(snapshot(&mut other.connect()).panes.len(), 1);
}

#[test]
fn a_custom_link_in_the_quick_terminal_opens_while_it_is_on_screen() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until("the workspace pane to arrive", || !window().panes.is_empty(), ());
    toggle();
    let quick = window().quick_terminal.unwrap();
    let click = || {
        answer(request::Payload::TerminalLinkClick(TerminalLinkClick {
            daemon_id: quick.daemon_id.clone(),
            pane_id: quick.pane_id.clone(),
            matched: Some(terminal_link_click::Match {
                text: b"REF-42".to_vec(),
                captures: vec![],
            }),
            target: Some(terminal_link_click::Target::UrlTemplate(
                "https://docs.example/$0".into(),
            )),
        }))
        .payload
    };
    let opens = |answered: &Option<response::Payload>| {
        matches!(answered, Some(response::Payload::TerminalLinkUrl(opened))
            if opened.url.as_deref() == Some("https://docs.example/REF-42"))
    };

    let shown = click();
    assert!(opens(&shown), "{shown:?}");
    assert_ok(&answer(request::Payload::CloseWindow(CloseWindow {})));
    let windowless = click();
    assert!(opens(&windowless), "it is drawn in a panel of its own: {windowless:?}");
    toggle();
    let hidden = click();
    assert!(matches!(hidden, Some(response::Payload::Failure(_))), "{hidden:?}");
}
