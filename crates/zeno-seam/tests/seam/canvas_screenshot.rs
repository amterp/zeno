//! A picture of a canvas's page, which only the shell can take: the core hands the shell a
//! numbered ask and waits for the answer carrying its number, for the CLI over the command
//! socket and for a program through the daemon's API alike. The shell here is a stand-in that
//! answers as the real one would, with the bytes a staged answer says.

use std::sync::Mutex;

use prost::Message;
use zeno::proto::{
    CanvasScreenshot, CanvasScreenshotTaken, Event, Request, Response, ScreenshotCanvas, event,
    request, response,
};
use zeno_harness::Daemon;

use crate::canvas::{answer, made, open, start};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR picture";

/// What the stand-in shell answers the next ask with.
#[derive(Clone)]
enum Staged {
    Picture(&'static [u8]),
    Refusal(&'static str),
}

static STAGED: Mutex<Option<Staged>> = Mutex::new(None);
static ASKED: Mutex<Vec<String>> = Mutex::new(Vec::new());

extern "C" fn shell(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this callback, per
    // include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    let Some(event::Payload::TakeCanvasScreenshot(asked)) = event.payload else { return };
    ASKED.lock().unwrap().push(asked.pane_id.clone());
    let staged = STAGED.lock().unwrap().clone().expect("the test staged an answer");
    // Answered from another thread, as the real shell answers once its web view has drawn.
    std::thread::spawn(move || {
        let taken = match staged {
            Staged::Picture(png) => CanvasScreenshotTaken {
                asked: asked.asked,
                screenshot: Some(CanvasScreenshot { png: png.to_vec(), width_px: 8, height_px: 6 }),
                refusal: String::new(),
            },
            Staged::Refusal(why) => CanvasScreenshotTaken {
                asked: asked.asked,
                refusal: why.into(),
                ..CanvasScreenshotTaken::default()
            },
        };
        let request = Request::new(request::Payload::CanvasScreenshotTaken(taken));
        let reply = Response::decode(zeno::dispatch(&request.encode_to_vec()).as_slice());
        assert!(matches!(reply.unwrap().payload, Some(response::Payload::Ok(_))));
    });
}

fn stage(staged: Staged) {
    *STAGED.lock().unwrap() = Some(staged);
}

fn screenshot(pane: &str) -> request::Payload {
    request::Payload::ScreenshotCanvas(ScreenshotCanvas {
        pane_id: pane.into(),
        ..ScreenshotCanvas::default()
    })
}

fn from_socket(payload: request::Payload, from: &str) -> response::Payload {
    let mut request = Request::new(payload);
    request.from_pane = from.into();
    let reply = zeno::dispatch_from_socket(&request.encode_to_vec());
    Response::decode(reply.as_slice()).expect("a response").payload.expect("an answer")
}

fn refusal(answered: response::Payload) -> String {
    match answered {
        response::Payload::Failure(failure) => failure.reason,
        other => panic!("expected a refusal: {other:?}"),
    }
}

fn picture(answered: response::Payload) -> CanvasScreenshot {
    match answered {
        response::Payload::CanvasScreenshot(shot) => shot,
        other => panic!("expected a picture: {other:?}"),
    }
}

#[test]
fn the_cli_gets_the_shells_picture_of_a_canvas_and_its_refusals_in_its_words() {
    let _turn = zeno::testing::fresh_session();
    ASKED.lock().unwrap().clear();
    zeno::ffi::zeno_set_event_callback(Some(shell));
    let daemon = Daemon::start_built();
    let opener = start(&daemon.zeno_config());
    let canvas = made(answer(open(&opener, false), &opener)).pane_id;

    stage(Staged::Picture(PNG));
    let named = picture(from_socket(screenshot(&canvas), ""));
    assert_eq!((named.png.as_slice(), named.width_px, named.height_px), (PNG, 8, 6));
    // With no pane named, the canvas the asking pane opened, as `canvas write` finds it.
    assert_eq!(picture(from_socket(screenshot(""), &opener)).png, PNG);
    assert_eq!(*ASKED.lock().unwrap(), [canvas.clone(), canvas.clone()]);

    stage(Staged::Refusal("the canvas is still loading its page; ask again once it shows"));
    assert_eq!(
        refusal(from_socket(screenshot(&canvas), "")),
        "the canvas is still loading its page; ask again once it shows"
    );
    stage(Staged::Picture(b"GIF89a"));
    assert_eq!(
        refusal(from_socket(screenshot(&canvas), "")),
        "the window sent a picture that is not PNG data"
    );

    // A terminal has no page, and the shell is never asked about it.
    ASKED.lock().unwrap().clear();
    let terminal = refusal(from_socket(screenshot(&opener), ""));
    assert!(terminal.contains("is not a canvas"), "{terminal}");
    assert!(ASKED.lock().unwrap().is_empty());

    // Only the window answers an ask, and only from outside the window is one made: its own
    // main thread is the one that would take the picture.
    let forged = CanvasScreenshotTaken { asked: 1, ..CanvasScreenshotTaken::default() };
    let forged = refusal(from_socket(request::Payload::CanvasScreenshotTaken(forged), &opener));
    assert!(forged.contains("sent by the window that draws it"), "{forged}");
    let from_window = refusal(answer(screenshot(&canvas), ""));
    assert!(from_window.contains("from outside the window"), "{from_window}");
    zeno::ffi::zeno_set_event_callback(None);
}

#[test]
fn a_program_gets_the_picture_through_the_daemon_from_the_window_attached_to_it() {
    let _turn = zeno::testing::fresh_session();
    ASKED.lock().unwrap().clear();
    zeno::ffi::zeno_set_event_callback(Some(shell));
    let daemon = Daemon::start_built();
    let opener = start(&daemon.zeno_config());
    let canvas = made(answer(open(&opener, false), &opener)).pane_id;
    let ask = |pane: &str| {
        daemon.api().ask(zeno_api::request::Request::Pane(zeno_api::PaneRequest {
            request: Some(zeno_api::pane_request::Request::ScreenshotCanvas(
                zeno_api::ScreenshotCanvas { pane: pane.into() },
            )),
        }))
    };

    stage(Staged::Picture(PNG));
    let shot = ask(&canvas);
    assert_eq!(shot.outcome(), zeno_api::Outcome::Done, "{:?}", shot.answer);
    let Some(zeno_api::answer::Detail::CanvasScreenshot(taken)) = &shot.answer.detail else {
        panic!("the answer carried no picture: {:?}", shot.answer);
    };
    assert_eq!((taken.png.as_slice(), taken.width_px, taken.height_px), (PNG, 8, 6));

    stage(Staged::Refusal("the canvas closed"));
    let refused = ask(&canvas);
    assert_eq!(refused.outcome(), zeno_api::Outcome::Refused);
    assert_eq!(refused.answer.reason, "the canvas closed");

    let terminal = ask(&opener);
    assert_eq!(terminal.answer.refusal(), zeno_api::Refusal::Invalid, "{:?}", terminal.answer);
    let gone = ask("p9nothere");
    assert_eq!(gone.answer.refusal(), zeno_api::Refusal::NotFound, "{:?}", gone.answer);
    assert_eq!(*ASKED.lock().unwrap(), [canvas.clone(), canvas]);
    zeno::ffi::zeno_set_event_callback(None);
}
