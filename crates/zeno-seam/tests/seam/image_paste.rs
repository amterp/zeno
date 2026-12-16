use prost::Message;
use std::io;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use zeno::proto::Response;
use zeno::proto::{FocusPane, PasteImage, PrepareImagePaste, SendToPane, request, response};
use zeno::testing::{image_queued_inputs, is_open_as};
use zeno_core::input::image::quoted_image_path;
use zeno_daemon_proto::Outcome;
use zeno_daemon_proto::connection;
use zeno_daemon_proto::{pane_request, session_request};
use zeno_harness::requests::{
    close_request, create, expect, in_new_tab, make, pane, session, until_text,
};
use zeno_harness::{Daemon, PATIENCE, until};
use zeno_harness::{Pump, Relay};

use super::held_notices::{HeldNotices, wait_if_held};
use super::surface_input::{answer, open_at, open_on, read};
use super::unreachable::health_of;
use zeno::testing::assert_ok;

/// How the last paste into `image-restart-shell` ended: its error, empty for none.
static IMAGE_FINISHED: Mutex<Option<String>> = Mutex::new(None);

extern "C" fn image_status(bytes: *const u8, len: usize) {
    // SAFETY: the callback owns a readable buffer for this call, as include/zeno.h defines.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = zeno::proto::Event::decode(bytes).unwrap();
    wait_if_held(&event);
    if let Some(zeno::proto::event::Payload::ImagePasteChanged(changed)) = event.payload
        && !changed.pasting
        && changed.pane_id == "image-restart-shell"
    {
        *IMAGE_FINISHED.lock().unwrap() = Some(changed.error);
    }
}

fn prepare() -> u64 {
    match answer(request::Payload::PrepareImagePaste(PrepareImagePaste::default())).payload {
        Some(response::Payload::ImagePastePrepared(prepared)) => prepared.upload_id,
        other => panic!("preparing the image answered {other:?}"),
    }
}

pub(super) fn capture(daemon: &Daemon, pane: &str) -> std::path::PathBuf {
    let path = daemon.root().join(format!("{pane}.input"));
    make(
        &mut daemon.connect(),
        pane_request::Create {
            command: Some(format!(
                "{}; echo READY; cat > {}",
                zeno_harness::stty("raw -echo"),
                path.display()
            )),
            ..create(pane, in_new_tab(pane))
        },
    );
    until_text(&mut daemon.connect(), pane, "READY");
    path
}

fn send(pane: &str, text: &str, enter: bool) {
    assert_ok(&send_text(pane, text, enter));
}

fn send_text(pane: &str, text: &str, enter: bool) -> Response {
    answer(request::Payload::SendToPane(SendToPane {
        pane_id: pane.into(),
        text: text.into(),
        enter,
        ..SendToPane::default()
    }))
}

fn send_behind_paste(pane: &'static str, text: &'static str, enter: bool) -> JoinHandle<Response> {
    let send = std::thread::spawn(move || send_text(pane, text, enter));
    until("the send to queue behind the paste", || image_queued_inputs("local", pane) > 0, ());
    send
}

fn refused(send: JoinHandle<Response>, reason: &str) {
    let response = send.join().unwrap();
    assert!(
        matches!(&response.payload, Some(response::Payload::Failure(failure))
        if failure.reason.contains(reason)),
        "{response:?}"
    );
}

fn until_durable(daemon: &Daemon, pane: &str) {
    let saved = daemon.root().join("daemon.state.json");
    until(
        "the shell pane to be durable",
        || std::fs::read_to_string(&saved).is_ok_and(|text| text.contains(&format!("{pane:?}"))),
        || std::fs::read_to_string(&saved).unwrap_or_default(),
    );
}

#[test]
fn image_completion_uses_its_original_pane_and_precedes_held_typing() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let first = capture(&daemon, "p1");
    let second = capture(&daemon, "p2");
    open_on(&daemon, "");
    assert_ok(&answer(request::Payload::FocusPane(FocusPane {
        pane_id: "p1".into(),
        daemon_id: "local".into(),
        without_waiting: false,
    })));
    let id = prepare();
    let held_send = send_behind_paste("p1", "AFTER", true);
    assert_ok(&answer(request::Payload::FocusPane(FocusPane {
        pane_id: "p2".into(),
        daemon_id: "local".into(),
        without_waiting: false,
    })));
    send("p2", "OTHER", false);
    until(
        "the other pane to receive input",
        || std::fs::read(&second).is_ok_and(|bytes| bytes == b"OTHER"),
        || format!("{:?}", std::fs::read(&second)),
    );
    assert_eq!(std::fs::read(&first).unwrap(), b"");

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.resize(5 << 20, 42);
    assert_ok(&answer(request::Payload::PasteImage(PasteImage {
        png: png.clone(),
        upload_id: id,
        error: String::new(),
    })));
    assert_ok(&held_send.join().unwrap());
    let cache = daemon.socket_path().with_extension("images");
    until(
        "the uploaded path and typing to arrive",
        || std::fs::read(&first).is_ok_and(|bytes| bytes.ends_with(b"AFTER\r")),
        || format!("{:?}", std::fs::read(&first)),
    );
    let saved = std::fs::read_dir(&cache)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "png"))
        .unwrap();
    assert_eq!(std::fs::read(&saved).unwrap(), png);
    let expected = format!("{}AFTER\r", quoted_image_path(saved.to_str().unwrap()).unwrap());
    assert_eq!(std::fs::read(&first).unwrap(), expected.as_bytes());
    assert_eq!(std::fs::read(&second).unwrap(), b"OTHER");
}

#[test]
fn a_send_released_after_an_image_returns_the_daemons_refusal() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(
        &mut control,
        pane_request::Create {
            command: Some(format!(
                "{}; printf ready; exec sleep 120",
                zeno_harness::stty("raw -echo")
            )),
            ..create("p1", in_new_tab("t1"))
        },
    );
    until_text(&mut control, "p1", "ready");
    let mut filling = zeno_harness::Input::connect(daemon.socket_path());
    let line = "x".repeat(256);
    for _ in 0..4096 {
        filling.send(
            "p1",
            zeno_daemon_proto::input_event::Input::Send(zeno_daemon_proto::input_event::Send {
                text: line.clone(),
                ..Default::default()
            }),
        );
    }
    expect(
        &mut control,
        session(session_request::Request::FollowLog(session_request::FollowLog { after: None })),
        Outcome::Done,
    );
    let dropped = r#""event":"daemon.input.dropped""#;
    let lines = control.logged_until(dropped, PATIENCE);
    assert!(lines.iter().any(|line| line.line.contains(dropped)), "the pane's queue stayed open");

    open_on(&daemon, "");
    let id = prepare();
    let held_send = send_behind_paste("p1", "one more", false);
    assert_ok(&answer(request::Payload::PasteImage(PasteImage {
        upload_id: id,
        png: b"\x89PNG\r\n\x1a\nimage".to_vec(),
        error: String::new(),
    })));
    refused(held_send, "stopped reading its input");
}

#[test]
fn failed_conversion_releases_return_and_allows_the_next_image() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let heard = capture(&daemon, "p1");
    open_on(&daemon, "");
    let id = prepare();
    let held_send = send_behind_paste("p1", "draft", true);
    assert_ok(&answer(request::Payload::PasteImage(PasteImage {
        upload_id: id,
        error: "conversion failed".into(),
        png: Vec::new(),
    })));
    assert_ok(&held_send.join().unwrap());
    until(
        "the failed paste to release typing",
        || std::fs::read(&heard).is_ok_and(|bytes| bytes == b"draft\r"),
        || format!("{:?}", std::fs::read(&heard)),
    );
    let next = prepare();
    assert_ne!(next, id);
    assert_ok(&answer(request::Payload::PasteImage(PasteImage {
        upload_id: next,
        error: "end this test's paste".into(),
        png: Vec::new(),
    })));
}

#[test]
fn a_shell_only_restart_discards_the_image_and_typing_before_conversion_completes() {
    let _turn = zeno::testing::fresh_session();
    let mut daemon = Daemon::start_built();
    capture(&daemon, "image-restart-shell");
    open_on(&daemon, "");
    *IMAGE_FINISHED.lock().unwrap() = None;
    zeno::ffi::zeno_set_event_callback(Some(image_status));
    let id = prepare();
    let held_send = send_behind_paste("image-restart-shell", "OLD_DRAFT", true);
    until_durable(&daemon, "image-restart-shell");
    daemon.kill();
    daemon.restart();
    until(
        "the window to observe the shell-only restart",
        || {
            let Some(response::Payload::Window(window)) =
                answer(request::Payload::ReadWindow(zeno::proto::ReadWindow::default())).payload
            else {
                return false;
            };
            window
                .daemons
                .iter()
                .any(|daemon| daemon.state == "connected" && daemon.detail.contains("restarted"))
        },
        || "the new shell has not reconnected".into(),
    );
    until(
        "the image hold to be canceled",
        || IMAGE_FINISHED.lock().unwrap().is_some(),
        || "no completed image status".into(),
    );
    refused(held_send, "discarded");
    assert_ok(&answer(request::Payload::PasteImage(PasteImage {
        upload_id: id,
        png: b"\x89PNG\r\n\x1a\nimage".to_vec(),
        error: String::new(),
    })));
    assert!(
        !daemon.socket_path().with_extension("images").exists(),
        "the old operation uploaded into the replacement daemon"
    );
    send("image-restart-shell", "printf 'NEW_SHELL_READY\\n'", true);
    until(
        "the replacement shell to consume its new input",
        || read("image-restart-shell").lines().any(|line| line.trim() == "NEW_SHELL_READY"),
        || read("image-restart-shell"),
    );
    assert!(!read("image-restart-shell").contains("OLD_DRAFT"));
    zeno::ffi::zeno_set_event_callback(None);
}

/// The window's record of a daemon shows a restart before the window has canceled the images it
/// was pasting there, and an image can finish converting in between.
#[test]
fn an_image_converted_before_the_window_acts_on_a_restart_is_discarded_with_its_typing() {
    let _turn = zeno::testing::fresh_session();
    let mut daemon = Daemon::start_built();
    capture(&daemon, "image-restart-shell");
    open_on(&daemon, "");
    *IMAGE_FINISHED.lock().unwrap() = None;
    zeno::ffi::zeno_set_event_callback(Some(image_status));
    let id = prepare();
    let held_send = send_behind_paste("image-restart-shell", "OLD_DRAFT", true);
    until_durable(&daemon, "image-restart-shell");
    let held = HeldNotices::at_a_bell(&daemon, "p2");
    daemon.kill();
    until("the window to lose the daemon", || health_of("local") == "stale", || health_of("local"));
    daemon.restart();
    until(
        "the window to reach the restarted daemon",
        || health_of("local") == "connected",
        || health_of("local"),
    );

    assert_ok(&answer(request::Payload::PasteImage(PasteImage {
        upload_id: id,
        png: b"\x89PNG\r\n\x1a\nimage".to_vec(),
        error: String::new(),
    })));
    until(
        "the paste to end",
        || IMAGE_FINISHED.lock().unwrap().is_some(),
        || "no completed image status".into(),
    );
    assert_eq!(*IMAGE_FINISHED.lock().unwrap(), Some(String::new()), "the paste was not discarded");
    refused(held_send, "discarded");
    assert!(
        !daemon.socket_path().with_extension("images").exists(),
        "the image was stored on the restarted daemon"
    );

    drop(held);
    until(
        "the restarted daemon's shell to take input",
        || {
            let sent = answer(request::Payload::SendToPane(SendToPane {
                pane_id: "image-restart-shell".into(),
                text: "printf 'NEW_SHELL_%s\\n' READY".into(),
                enter: true,
                ..SendToPane::default()
            }));
            !matches!(sent.payload, Some(response::Payload::Failure(_)))
                && read("image-restart-shell").contains("NEW_SHELL_READY")
        },
        || read("image-restart-shell"),
    );
    let shell = read("image-restart-shell");
    assert!(!shell.contains("OLD_DRAFT") && !shell.contains(".png"), "{shell}");
    zeno::ffi::zeno_set_event_callback(None);
}

#[derive(Default)]
struct UploadGate {
    state: Mutex<(bool, bool)>,
    changed: Condvar,
}

impl Pump for UploadGate {
    fn carry(&self, mut client: UnixStream, daemon: &Path) {
        let Ok(mut upstream) = UnixStream::connect(daemon) else { return };
        let Ok(Some(hello)) = connection::receive::<zeno_daemon_proto::Hello>(&mut client) else {
            return;
        };
        if connection::send(&mut upstream, &hello).is_err() {
            return;
        }
        let mut answers = upstream.try_clone().unwrap();
        let mut receiver = client.try_clone().unwrap();
        std::thread::spawn(move || {
            let _ = io::copy(&mut answers, &mut receiver);
            let _ = receiver.shutdown(Shutdown::Both);
        });
        if hello.client == "zeno image paste" {
            let mut state = self.state.lock().unwrap();
            state.0 = true;
            self.changed.notify_all();
            while !state.1 {
                state = self.changed.wait(state).unwrap();
            }
        }
        let _ = io::copy(&mut client, &mut upstream);
        let _ = upstream.shutdown(Shutdown::Both);
    }
}

struct ReleaseUpload(Arc<UploadGate>);

impl Drop for ReleaseUpload {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().1 = true;
        self.0.changed.notify_all();
    }
}

#[test]
fn an_upload_blocked_on_writes_does_not_block_another_panes_input() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let first = capture(&daemon, "p1");
    let second = capture(&daemon, "p2");
    let gate = Arc::new(UploadGate::default());
    let release = ReleaseUpload(gate.clone());
    let relay = Relay::start(daemon.root(), daemon.socket_path(), gate.clone());
    open_at(&relay.zeno_config());
    assert_ok(&answer(request::Payload::FocusPane(FocusPane {
        pane_id: "p1".into(),
        daemon_id: "local".into(),
        without_waiting: false,
    })));
    let id = prepare();
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.resize(5 << 20, 42);
    assert_ok(&answer(request::Payload::PasteImage(PasteImage {
        png,
        upload_id: id,
        error: String::new(),
    })));
    until(
        "the upload to meet backpressure",
        || gate.state.lock().unwrap().0,
        || "the image connection has not dialed".into(),
    );
    let held_send = send_behind_paste("p1", "AFTER", true);
    send("p2", "OTHER", false);
    until(
        "the other pane to receive input while the upload cannot write",
        || std::fs::read(&second).is_ok_and(|bytes| bytes == b"OTHER"),
        || format!("{:?}", std::fs::read(&second)),
    );
    assert_eq!(std::fs::read(&first).unwrap(), b"");
    drop(release);
    assert_ok(&held_send.join().unwrap());
    until(
        "the image path and typing to arrive after writes resume",
        || {
            std::fs::read(&first)
                .is_ok_and(|bytes| bytes.starts_with(b"\"") && bytes.ends_with(b"AFTER\r"))
        },
        || format!("{:?}", std::fs::read(&first)),
    );
}

/// How the last paste into `REOPENED` ended: its error, empty for none.
static REOPENED_FINISHED: Mutex<Option<String>> = Mutex::new(None);
const REOPENED: &str = "image-reopened-shell";

extern "C" fn reopened_status(bytes: *const u8, len: usize) {
    // SAFETY: the callback owns a readable buffer for this call, as include/zeno.h defines.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = zeno::proto::Event::decode(bytes).unwrap();
    wait_if_held(&event);
    if let Some(zeno::proto::event::Payload::ImagePasteChanged(changed)) = &event.payload
        && !changed.pasting
        && changed.pane_id == REOPENED
    {
        *REOPENED_FINISHED.lock().unwrap() = Some(changed.error.clone());
    }
    if let Some(zeno::proto::event::Payload::PaneStateChanged(pane)) = &event.payload
        && pane.rang
        && pane.pane_id == "p3"
    {
        *P3_RANG.lock().unwrap() = true;
    }
}

/// Whether the window has acted on a bell in `p3`, and so on everything its daemon said before.
static P3_RANG: Mutex<bool> = Mutex::new(false);

fn prepare_in(pane: &str) -> Response {
    answer(request::Payload::PrepareImagePaste(PrepareImagePaste {
        daemon_id: "local".into(),
        pane_id: pane.into(),
    }))
}

/// Begins an image paste into a capturing shell, then closes and reopens that shell while the
/// window acts on nothing its daemon says, until its record holds the reopened pane. The window
/// then knows of the reopen but has not acted on the close.
fn paste_across_a_reopen(
    daemon: &Daemon,
) -> (u64, std::path::PathBuf, HeldNotices, JoinHandle<Response>) {
    capture(daemon, REOPENED);
    until_durable(daemon, REOPENED);
    open_on(daemon, "");
    *REOPENED_FINISHED.lock().unwrap() = None;
    zeno::ffi::zeno_set_event_callback(Some(reopened_status));
    let id = match prepare_in(REOPENED).payload {
        Some(response::Payload::ImagePastePrepared(prepared)) => prepared.upload_id,
        other => panic!("preparing the image answered {other:?}"),
    };
    // A draft for the pane that closes, which its shell would run on reaching the new one.
    let held_send = send_behind_paste(REOPENED, "OLD_DRAFT", true);
    let held = HeldNotices::at_a_bell(daemon, "p2");
    expect(&mut daemon.connect(), close_request(REOPENED), Outcome::Done);
    let reopen = pane(pane_request::Request::Reopen(pane_request::Reopen {
        pane: REOPENED.into(),
        tab: "t-reopened".into(),
    }));
    expect(&mut daemon.connect(), reopen, Outcome::Done);
    // Closed once, so reopened after its first close.
    until(
        "the window's record to hold the reopened pane",
        || is_open_as("local", REOPENED, Some(1)),
        || format!("never reopened: {}", is_open_as("local", REOPENED, None)),
    );
    // A reopened pane starts a shell rather than the command it was made with.
    let captured = daemon.root().join(format!("{REOPENED}.reopened.input"));
    daemon.type_into(
        REOPENED,
        &format!(
            "{}; printf 'RE%s\\n' OPENED; cat > {}",
            zeno_harness::stty("raw -echo"),
            captured.display()
        ),
    );
    until_text(&mut daemon.connect(), REOPENED, "REOPENED");
    (id, captured, held, held_send)
}

/// Ends the paste begun before the reopen with `error`, none for a converted image, and checks
/// that nothing of the closed pane's reaches the reopened one, typing into which is not held
/// behind that paste.
fn end_the_closed_panes_paste(error: &str) {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let (id, captured, held, held_send) = paste_across_a_reopen(&daemon);

    send(REOPENED, "AFTER", false);
    refused(held_send, "discarded");
    until(
        "typing to reach the reopened pane",
        || std::fs::read(&captured).is_ok_and(|bytes| bytes.ends_with(b"AFTER")),
        || format!("{:?}", std::fs::read(&captured)),
    );
    assert_ok(&answer(request::Payload::PasteImage(PasteImage {
        upload_id: id,
        png: b"\x89PNG\r\n\x1a\nimage".to_vec(),
        error: error.into(),
    })));
    until(
        "the paste to end",
        || REOPENED_FINISHED.lock().unwrap().is_some(),
        || "no completed image status".into(),
    );
    drop(held);
    send(REOPENED, "LAST", false);
    until(
        "the last typing to reach the reopened pane",
        || std::fs::read(&captured).is_ok_and(|bytes| bytes.ends_with(b"LAST")),
        || format!("{:?}", std::fs::read(&captured)),
    );
    assert_eq!(
        std::fs::read(&captured).unwrap(),
        b"AFTERLAST",
        "the closed pane's image or draft reached the reopened pane"
    );
    zeno::ffi::zeno_set_event_callback(None);
}

#[test]
fn an_image_for_a_pane_that_closed_is_not_typed_into_the_pane_reopened_in_its_place() {
    end_the_closed_panes_paste("");
}

#[test]
fn a_failed_image_for_a_pane_that_closed_does_not_release_its_draft_into_the_reopened_pane() {
    end_the_closed_panes_paste("the clipboard image could not be converted");
}

#[test]
fn a_close_acted_on_late_keeps_an_image_pasted_into_the_reopened_pane() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let (_closed, captured, held, held_send) = paste_across_a_reopen(&daemon);

    let prepared = prepare_in(REOPENED);
    let Some(response::Payload::ImagePastePrepared(prepared)) = prepared.payload else {
        panic!("the reopened pane refused an image: {prepared:?}");
    };
    refused(held_send, "discarded");
    *P3_RANG.lock().unwrap() = false;
    make(&mut daemon.connect(), create("p3", in_new_tab("t3")));
    daemon.type_into("p3", r"printf '\a'");
    drop(held);
    until(
        "the window to act on the close and on everything after it",
        || *P3_RANG.lock().unwrap(),
        || "the window never acted on the bell in p3".into(),
    );
    assert_ok(&answer(request::Payload::PasteImage(PasteImage {
        upload_id: prepared.upload_id,
        png: b"\x89PNG\r\n\x1a\nimage".to_vec(),
        error: String::new(),
    })));
    until(
        "the image path to reach the reopened pane",
        || std::fs::read(&captured).is_ok_and(|bytes| bytes.ends_with(b".png\"")),
        || format!("{:?}", std::fs::read(&captured)),
    );
    let typed = String::from_utf8(std::fs::read(&captured).unwrap()).unwrap();
    assert!(!typed.contains("OLD_DRAFT"), "the closed pane's draft reached the reopened one");
    zeno::ffi::zeno_set_event_callback(None);
}
