//! Files dropped from the Finder on a pane on this machine, and cmd-clicked links in one: the
//! window types the escaped paths into the pane they landed on, and leaves a link to this
//! machine's own loopback for the shell to open as it is. Copying to an SSH machine and
//! forwarding its ports need a real one, and are `./dev --ssh`'s.

use prost::Message;
use zeno::proto::{DropFiles, FocusPane, OpenPaneLink, Request, Response, request, response};
use zeno::testing::assert_ok;
use zeno_harness::{Daemon, until};

use super::image_paste::capture;
use super::surface_input::{answer, open_on};

fn drop_on(pane: &str, paths: &[&str]) -> Response {
    answer(request::Payload::DropFiles(DropFiles {
        daemon_id: "local".into(),
        pane_id: pane.into(),
        paths: paths.iter().map(|path| (*path).to_string()).collect(),
    }))
}

#[test]
fn dropped_paths_are_typed_escaped_into_the_pane_they_landed_on() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let landed = capture(&daemon, "p1");
    let focused = capture(&daemon, "p2");
    open_on(&daemon, "");
    assert_ok(&answer(request::Payload::FocusPane(FocusPane {
        pane_id: "p2".into(),
        daemon_id: "local".into(),
        without_waiting: false,
    })));

    assert_ok(&drop_on("p1", &["/Users/me/My Shots/it's (1).png", "/tmp/plain.txt"]));
    let typed = br"/Users/me/My\ Shots/it\'s\ \(1\).png /tmp/plain.txt";
    until(
        "the escaped paths to reach the pane they were dropped on",
        || std::fs::read(&landed).is_ok_and(|bytes| bytes.ends_with(typed)),
        || format!("{:?}", String::from_utf8_lossy(&std::fs::read(&landed).unwrap_or_default())),
    );
    assert_eq!(std::fs::read(&focused).unwrap(), b"", "the focused pane was not typed into");
}

#[test]
fn a_dropped_path_that_could_end_the_line_is_refused_whole() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let landed = capture(&daemon, "p1");
    open_on(&daemon, "");

    let refused = drop_on("p1", &["/tmp/fine.txt", "/tmp/evil\nrm -rf ~"]);
    assert!(
        matches!(&refused.payload, Some(response::Payload::Failure(failure))
            if failure.reason.contains("line break")),
        "{refused:?}"
    );
    let relative = drop_on("p1", &["notes.txt"]);
    assert!(matches!(relative.payload, Some(response::Payload::Failure(_))), "{relative:?}");
    assert_ok(&drop_on("p1", &["/tmp/after.txt"]));
    until(
        "the later drop to arrive",
        || std::fs::read(&landed).is_ok_and(|bytes| bytes.ends_with(b"/tmp/after.txt")),
        || format!("{:?}", std::fs::read(&landed)),
    );
    assert_eq!(std::fs::read(&landed).unwrap(), b"/tmp/after.txt", "nothing else was typed");
}

#[test]
fn a_link_in_a_pane_on_this_machine_is_left_for_the_shell_to_open() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    capture(&daemon, "p1");
    open_on(&daemon, "");
    for url in ["http://localhost:3000/app", "https://example.com/"] {
        let answered = answer(request::Payload::OpenPaneLink(OpenPaneLink {
            daemon_id: "local".into(),
            pane_id: "p1".into(),
            url: url.into(),
        }));
        assert!(
            matches!(answered.payload, Some(response::Payload::PaneLinkOpening(ref opening))
                if !opening.forwarding),
            "{url}: {answered:?}"
        );
    }
}

/// A canvas has links of its own, and one on this machine means this machine's loopback.
#[test]
fn a_link_in_a_canvas_on_this_machine_is_left_for_the_shell_to_open() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    capture(&daemon, "p1");
    open_on(&daemon, "");
    let opened = answer(super::canvas::open("p1", false));
    let Some(response::Payload::Made(canvas)) = opened.payload else {
        panic!("opening the canvas returned {opened:?}")
    };
    let answered = answer(request::Payload::OpenPaneLink(OpenPaneLink {
        daemon_id: "local".into(),
        pane_id: canvas.pane_id,
        url: "http://localhost:3000/app".into(),
    }));
    assert!(
        matches!(answered.payload, Some(response::Payload::PaneLinkOpening(ref opening))
            if !opening.forwarding),
        "{answered:?}"
    );
}

#[test]
fn a_drop_or_a_link_click_sent_over_the_socket_is_refused() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let landed = capture(&daemon, "p1");
    open_on(&daemon, "");
    let over_socket = |payload| {
        let bytes = zeno::dispatch_from_socket(&Request::new(payload).encode_to_vec());
        Response::decode(bytes.as_slice()).expect("the core answers with a response")
    };

    for payload in [
        request::Payload::DropFiles(DropFiles {
            daemon_id: "local".into(),
            pane_id: "p1".into(),
            paths: vec!["/tmp/plain.txt".into()],
        }),
        request::Payload::OpenPaneLink(OpenPaneLink {
            daemon_id: "local".into(),
            pane_id: "p1".into(),
            url: "http://localhost:3000/".into(),
        }),
    ] {
        let refused = over_socket(payload);
        assert!(
            matches!(&refused.payload, Some(response::Payload::Failure(failure))
                if failure.reason.contains("in the window itself")),
            "{refused:?}"
        );
    }
    assert_eq!(std::fs::read(&landed).unwrap(), b"", "nothing was typed into the pane");
}
