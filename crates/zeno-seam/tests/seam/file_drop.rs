//! Files dropped from the Finder on a pane on this machine, and cmd-clicked links in one: the
//! window types the escaped paths into the pane they landed on, and leaves a link to this
//! machine's own loopback for the shell to open as it is. Copying to an SSH machine and
//! forwarding its ports need a real one, and are `./dev --ssh`'s. Files dragged out of a pane are
//! found here when they are on this machine. A copy that an SSH machine makes within itself needs
//! only its daemon.

use std::sync::{Mutex, PoisonError};

use prost::Message;
use zeno::proto::{
    CancelCopy, DropFiles, Event, FetchPaneFile, FocusPane, OpenPaneLink, PaneFilesResolved,
    Request, ResolvePaneFiles, Response, RunningCopy, event, request, response,
};
use zeno::testing::assert_ok;
use zeno_daemon_proto as daemon_proto;
use zeno_harness::requests::session;
use zeno_harness::{Control, Daemon, HeldCopies, until, until_some};

use super::image_paste::capture;
use super::ssh_latency::Machines;
use super::surface_input::{answer, open_on};
use super::windows::{EVENTS, forget_events, note as note_all};

fn drop_on(pane: &str, paths: &[&str]) -> Response {
    answer(request::Payload::DropFiles(DropFiles {
        daemon_id: "local".into(),
        pane_id: pane.into(),
        paths: paths.iter().map(|path| (*path).to_string()).collect(),
        ..DropFiles::default()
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
    let typed = br"/Users/me/My\ Shots/it\'s\ \(1\).png /tmp/plain.txt ";
    until(
        "the escaped paths to reach the pane they were dropped on",
        || std::fs::read(&landed).is_ok_and(|bytes| bytes.ends_with(typed)),
        || format!("{:?}", String::from_utf8_lossy(&std::fs::read(&landed).unwrap_or_default())),
    );
    assert_ok(&drop_on("p1", &["/tmp/second.txt"]));
    let both = [typed.as_slice(), b"/tmp/second.txt "].concat();
    until(
        "the second drop to follow the first as a word of its own",
        || std::fs::read(&landed).is_ok_and(|bytes| bytes == both),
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
        || std::fs::read(&landed).is_ok_and(|bytes| bytes.ends_with(b"/tmp/after.txt ")),
        || format!("{:?}", std::fs::read(&landed)),
    );
    assert_eq!(std::fs::read(&landed).unwrap(), b"/tmp/after.txt ", "nothing else was typed");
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
fn what_only_a_person_may_do_with_files_and_links_is_refused_over_the_socket() {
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
            ..DropFiles::default()
        }),
        request::Payload::ResolvePaneFiles(ResolvePaneFiles::default()),
        request::Payload::FetchPaneFile(FetchPaneFile::default()),
        request::Payload::CancelCopy(CancelCopy::default()),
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

/// The copies the shell was last told of.
fn copies_shown() -> Option<Vec<RunningCopy>> {
    let events = EVENTS.lock().unwrap_or_else(PoisonError::into_inner);
    events.iter().rev().find_map(|event| match &event.payload {
        Some(event::Payload::CopiesChanged(changed)) => Some(changed.copies.clone()),
        _ => None,
    })
}

/// Starts a copy within the SSH machine, and gives the directory it goes into, what is shown of it
/// and the connection that asked for it.
fn copy_within_far(machines: &Machines) -> (std::path::PathBuf, RunningCopy, Control) {
    forget_events();
    zeno::ffi::zeno_set_event_callback(Some(note_all));
    let from = machines.far().root().join("large.bin");
    let to = machines.far().root().join("to");
    std::fs::write(&from, "contents").unwrap();
    std::fs::create_dir(&to).unwrap();
    let place = |path: &std::path::Path| daemon_proto::CopyPlace {
        path: path.to_str().unwrap().into(),
        ..daemon_proto::CopyPlace::default()
    };
    let mut asking = machines.far().connect();
    asking.send(session(daemon_proto::session_request::Request::RunCopy(daemon_proto::RunCopy {
        id: "within".into(),
        sources: vec![place(&from)],
        target: Some(daemon_proto::run_copy::Target::Into(place(&to))),
    })));

    let shown = until_some("the copy to be shown", || copies_shown().filter(|all| !all.is_empty()));
    let [copy] = shown.as_slice() else { panic!("{shown:?}") };
    (to, copy.clone(), asking)
}

fn until_no_copy_is_shown() {
    until(
        "the copy to be gone",
        || copies_shown().is_some_and(|copies| copies.is_empty()),
        || format!("{:?}", copies_shown()),
    );
    zeno::ffi::zeno_set_event_callback(None);
}

/// It is shown and canceled as any other copy is, though this machine's daemon has no part in it.
#[test]
fn a_copy_within_an_ssh_machine_is_shown_with_that_machine_and_can_be_canceled() {
    let _turn = zeno::testing::fresh_session();
    let held = HeldCopies::begin("held-seam-copies");
    let machines = Machines::start_with("", &[("PATH", &held.path())]);
    let (to, copy, _asking) = copy_within_far(&machines);
    assert_eq!((copy.title.as_str(), copy.machine.as_str()), ("large.bin", "devenv"));
    assert!(!copy.ends_with_app, "quitting the app ends no copy that it did not ask for");
    assert_ok(&answer(request::Payload::CancelCopy(CancelCopy { id: copy.id })));
    until_no_copy_is_shown();
    assert_eq!(std::fs::read_dir(&to).unwrap().count(), 0, "a canceled copy leaves nothing");
}

#[test]
fn a_machine_that_is_taken_out_of_the_config_takes_its_copies_off_the_screen() {
    let _turn = zeno::testing::fresh_session();
    let held = HeldCopies::begin("held-seam-detached");
    let machines = Machines::start_with("", &[("PATH", &held.path())]);
    let _copying = copy_within_far(&machines);
    machines.forget_far();
    until_no_copy_is_shown();
}

static FOUND: Mutex<Vec<PaneFilesResolved>> = Mutex::new(Vec::new());

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which
    // is the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    if let Some(event::Payload::PaneFilesResolved(found)) = event.payload {
        FOUND.lock().unwrap().push(found);
    }
}

fn files_of(request_id: u64, urls: &[String]) -> PaneFilesResolved {
    assert_ok(&answer(request::Payload::ResolvePaneFiles(ResolvePaneFiles {
        request_id,
        daemon_id: "local".into(),
        urls: urls.to_vec(),
        ..ResolvePaneFiles::default()
    })));
    until_some("the links to be answered", || {
        FOUND.lock().unwrap().iter().find(|found| found.request_id == request_id).cloned()
    })
}

#[test]
fn a_file_link_is_found_on_the_machine_it_names_and_dropped_as_its_path() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let landed = capture(&daemon, "p1");
    open_on(&daemon, "");
    zeno::ffi::zeno_set_event_callback(Some(note));

    let here = landed.with_file_name("to drag");
    std::fs::create_dir_all(&here).unwrap();
    let here = here.to_str().unwrap();
    std::fs::write(format!("{here}/a b.txt"), b"x").unwrap();
    let linked = here.replace(' ', "%20");
    let uname = std::process::Command::new("uname").arg("-n").output().unwrap().stdout;
    let host = String::from_utf8(uname).unwrap().trim().to_string();

    let found = files_of(
        1,
        &[
            format!("file://{host}{linked}/a%20b.txt"),
            format!("file://{linked}"),
            format!("file://localhost{linked}"),
        ],
    );
    assert_eq!(found.error, "");
    let named: Vec<(&str, &str, bool)> = found
        .files
        .iter()
        .map(|file| (file.machine.as_str(), file.path.as_str(), file.folder))
        .collect();
    let file = format!("{here}/a b.txt");
    assert_eq!(named, [("", file.as_str(), false), ("", here, true), ("", here, true)]);

    let elsewhere = files_of(2, &[format!("file://no-such-machine{linked}")]);
    assert!(elsewhere.error.contains("no-such-machine"), "{elsewhere:?}");
    assert!(elsewhere.files.is_empty());
    let missing = files_of(3, &[format!("file://{linked}/gone")]);
    assert!(missing.error.contains("/gone"), "{missing:?}");

    assert_ok(&answer(request::Payload::DropFiles(DropFiles {
        daemon_id: "local".into(),
        pane_id: "p1".into(),
        files: found.files[..1].to_vec(),
        ..DropFiles::default()
    })));
    until(
        "the dragged file's path to be typed",
        || std::fs::read(&landed).is_ok_and(|bytes| bytes.ends_with(br"/a\ b.txt ")),
        || format!("{:?}", std::fs::read(&landed)),
    );
    zeno::ffi::zeno_set_event_callback(None);
}
