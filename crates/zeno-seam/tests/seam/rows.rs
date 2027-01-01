//! A pane of rows is drawn with a terminal surface, though no program runs in it.

use zeno::proto::{CopyMode, ReadWindow, SendToPane, SplitPane, ViewChanged, request, response};
use zeno_harness::{Daemon, built_daemon, until_some};

use crate::canvas::{answer, made, start};

#[test]
fn a_pane_of_rows_gets_a_bridge_and_copy_mode_and_no_text() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_with(built_daemon(), &[("ZENO_DAEMON_TEST_TYPES", "1")]);
    let opener = start(&daemon.zeno_config());
    let split = SplitPane {
        pane_id: opener.clone(),
        side: "right".into(),
        r#type: "test.row".into(),
        args_json: r#"{"text":"one line"}"#.into(),
        ..SplitPane::default()
    };
    let rows = made(answer(request::Payload::SplitPane(split), &opener)).pane_id;

    let socket = until_some("the window to give the pane of rows a bridge", || {
        let view = view();
        let leaf = crate::view::find_pane(&view, &rows)?;
        (!leaf.link_socket_path.is_empty()).then(|| leaf.link_socket_path.clone())
    });
    assert!(std::path::Path::new(&socket).exists());

    let copying = CopyMode { daemon_id: "local".into(), pane_id: rows.clone() };
    let copying = answer(request::Payload::CopyMode(copying), "");
    assert!(matches!(copying, response::Payload::Ok(_)), "{copying:?}");

    let typed = SendToPane { pane_id: rows, text: "hello".into(), ..SendToPane::default() };
    let typed = answer(request::Payload::SendToPane(typed), "");
    let response::Payload::Failure(refused) = typed else { panic!("{typed:?}") };
    assert!(refused.reason.contains("no program runs in it"), "{}", refused.reason);
}

fn view() -> ViewChanged {
    let window = answer(request::Payload::ReadWindow(ReadWindow::default()), "");
    let response::Payload::Window(window) = window else { panic!("{window:?}") };
    *window.view.unwrap_or_default()
}
