//! A pane of rows is drawn with a terminal surface, though no program runs in it.

use std::sync::Mutex;

use prost::Message;
use zeno::proto::{
    CopyMode, CreateTab, Event, FindInList, FindPane, FocusPane, ListSearched, ReadPane,
    ReadWindow, ReattachPane, SendToPane, SplitPane, ViewChanged, WatchPanes, event, request,
    response,
};
use zeno_harness::{Daemon, built_daemon, until, until_some};

use crate::agent_states::{frame, watching};
use crate::canvas::{answer, made, start, start_serving};

#[test]
fn a_pane_of_rows_gets_a_bridge_and_copy_mode_and_refuses_text_that_nothing_takes() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_with(built_daemon(), &[("ZENO_DAEMON_TEST_TYPES", "1")]);
    let rows = beside(&start(&daemon.zeno_config()));

    let socket = until_some("the window to give the pane of rows a bridge", || {
        let view = view();
        let leaf = crate::view::find_pane(&view, &rows)?;
        (!leaf.link_socket_path.is_empty()).then(|| leaf.link_socket_path.clone())
    });
    assert!(std::path::Path::new(&socket).exists());

    let copying = CopyMode { daemon_id: "local".into(), pane_id: rows.clone() };
    let copying = answer(request::Payload::CopyMode(copying), "");
    assert!(matches!(copying, response::Payload::Ok(_)), "{copying:?}");

    let reattach = ReattachPane { pane_id: rows.clone(), ..ReattachPane::default() };
    let reattached = answer(request::Payload::ReattachPane(reattach), "");
    assert!(matches!(reattached, response::Payload::Ok(_)), "{reattached:?}");

    let typed = SendToPane { pane_id: rows, text: "hello".into(), ..SendToPane::default() };
    let typed = answer(request::Payload::SendToPane(typed), "");
    let response::Payload::Failure(refused) = typed else { panic!("{typed:?}") };
    assert!(refused.reason.contains("takes text now"), "{}", refused.reason);
    assert!(refused.reason.contains("--key"), "{}", refused.reason);
}

#[test]
fn a_wait_for_the_state_of_a_pane_of_rows_names_what_can_be_waited_for() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_with(built_daemon(), &[("ZENO_DAEMON_TEST_TYPES", "1")]);
    let socket = daemon.root().join("command.sock");
    let rows = beside(&start_serving(&daemon.zeno_config(), &socket));

    let asked =
        WatchPanes { pane_ids: vec![rows], until: vec!["idle".into()], ..WatchPanes::default() };
    let refused = frame(&mut watching(&socket, asked)).payload;
    let Some(response::Payload::Failure(refused)) = refused else { panic!("{refused:?}") };
    assert!(refused.reason.contains("no program runs in it"), "{}", refused.reason);
    assert!(refused.reason.contains("zeno pane next-event"), "{}", refused.reason);
}

#[test]
fn what_a_pane_of_rows_shows_is_read_and_searched() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_with(built_daemon(), &[("ZENO_DAEMON_TEST_TYPES", "1")]);
    let rows = beside(&start(&daemon.zeno_config()));

    let read = || {
        let read = ReadPane { pane_id: rows.clone(), rows: 5, ..ReadPane::default() };
        match answer(request::Payload::ReadPane(read), "") {
            response::Payload::PaneText(read) => read.text,
            refused => format!("{refused:?}"),
        }
    };
    until("the row to be read", || read().contains("one line"), read);

    let find = FindPane { pane_id: rows, text: "one line".into(), ..FindPane::default() };
    let found = answer(request::Payload::FindPane(find), "");
    let response::Payload::PaneMatches(found) = found else { panic!("{found:?}") };
    assert_eq!(found.rows.len(), 1);
}

static SEARCHED: Mutex<Vec<ListSearched>> = Mutex::new(Vec::new());

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which
    // is the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    if let Some(event::Payload::ListSearched(searched)) = event.payload {
        SEARCHED.lock().unwrap().push(searched);
    }
}

#[test]
fn the_find_bar_hears_how_many_items_match_and_which_one_the_list_went_to() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_with(built_daemon(), &[("ZENO_DAEMON_TEST_TYPES", "1")]);
    let opener = start(&daemon.zeno_config());
    zeno::ffi::zeno_set_event_callback(Some(note));
    let split = SplitPane {
        pane_id: opener.clone(),
        side: "right".into(),
        r#type: "test.list".into(),
        ..SplitPane::default()
    };
    let list = made(answer(request::Payload::SplitPane(split), &opener)).pane_id;
    let find = |request_id, pane: &str, forward| {
        let find = FindInList {
            request_id,
            daemon_id: "local".into(),
            pane_id: pane.into(),
            text: "item 9999".into(),
            forward,
            from: None,
        };
        let asked = answer(request::Payload::FindInList(find), "");
        assert!(matches!(asked, response::Payload::Ok(_)), "{asked:?}");
        until_some("the search to be answered", || {
            let searched = SEARCHED.lock().unwrap();
            searched.iter().find(|searched| searched.request_id == request_id).cloned()
        })
    };
    let mut asks = 1..;
    let counted = until_some("the list to be drawn", || {
        Some(find(asks.next()?, &list, None)).filter(|counted| counted.has_list)
    });
    assert_eq!((counted.matching, counted.at, counted.error.as_str()), (1, None, ""));
    assert_eq!(find(1001, &list, Some(true)).at, Some(0));
    assert!(!find(1002, &opener, None).has_list, "a shell shows no list");
    assert!(find(1003, "gone", None).error.contains("no pane gone"));
}

#[test]
fn a_list_hears_whether_a_window_shows_its_pane() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_with(built_daemon(), &[("ZENO_DAEMON_TEST_TYPES", "1")]);
    let opener = start(&daemon.zeno_config());
    let split = SplitPane {
        pane_id: opener.clone(),
        side: "right".into(),
        r#type: "test.on_screen".into(),
        ..SplitPane::default()
    };
    let list = made(answer(request::Payload::SplitPane(split), &opener)).pane_id;
    let read = || {
        let read = ReadPane { pane_id: list.clone(), rows: 5, ..ReadPane::default() };
        match answer(request::Payload::ReadPane(read), "") {
            response::Payload::PaneText(read) => read.text,
            refused => format!("{refused:?}"),
        }
    };
    until("the list to be on screen", || read().contains("true]"), read);

    let tab = CreateTab { take_focus: true, ..CreateTab::default() };
    made(answer(request::Payload::CreateTab(tab), &opener));
    until("the list to be behind another tab", || read().contains("false]"), read);

    let focus = FocusPane { pane_id: list.clone(), ..FocusPane::default() };
    answer(request::Payload::FocusPane(focus), "");
    until("the list to be on screen again", || read().contains("true]"), read);
}

/// Makes a pane of rows beside `opener`, and gives its id.
fn beside(opener: &str) -> String {
    let split = SplitPane {
        pane_id: opener.into(),
        side: "right".into(),
        r#type: "test.row".into(),
        args_json: r#"{"text":"one line"}"#.into(),
        ..SplitPane::default()
    };
    made(answer(request::Payload::SplitPane(split), opener)).pane_id
}

fn view() -> ViewChanged {
    let window = answer(request::Payload::ReadWindow(ReadWindow::default()), "");
    let response::Payload::Window(window) = window else { panic!("{window:?}") };
    *window.view.unwrap_or_default()
}
