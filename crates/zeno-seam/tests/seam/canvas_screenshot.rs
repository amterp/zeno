//! A picture of a canvas's page or of a whole window, or a scroll of a canvas, which only the shell
//! can do: the core hands the shell a numbered ask and waits for the answer carrying its number, for the CLI over the command
//! socket and for a program through the daemon's API alike. The shell here is a stand-in that
//! answers as the real one would, with the bytes a staged answer says.

use std::sync::Mutex;

use prost::Message;
use zeno::proto::{
    CanvasScreenshot, CanvasScreenshotTaken, CanvasScrollAnswered, CanvasScrolled, Event,
    GiveInput, InputAnswered, InputClick, InputGiven, Request, Response, ScreenshotCanvas,
    ScreenshotWindow, ScrollCanvas, ScrollCanvasPage, SendInput, WindowScreenshot,
    WindowScreenshotTaken, event, request, response, scroll_canvas_page::Target, send_input,
};
use zeno_harness::Daemon;

use crate::canvas::{answer, made, open, start};
use crate::workspace::{keyboard_in, one_window, quiet_session, tabs_of, until_workspace};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR picture";

/// What the stand-in shell answers the next ask with.
#[derive(Clone)]
enum Staged {
    Picture(&'static [u8]),
    Refusal(&'static str),
}

static STAGED: Mutex<Option<Staged>> = Mutex::new(None);
static ASKED: Mutex<Vec<String>> = Mutex::new(Vec::new());
static WHOLE: Mutex<Vec<bool>> = Mutex::new(Vec::new());
static SCROLLED: Mutex<Vec<Option<Target>>> = Mutex::new(Vec::new());

extern "C" fn shell(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this callback, per
    // include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    let asked = match event.payload {
        Some(event::Payload::TakeCanvasScreenshot(asked)) => asked,
        Some(event::Payload::TakeWindowScreenshot(asked)) => {
            return answer_window(asked.asked, event.window);
        }
        Some(event::Payload::GiveInput(asked)) => return answer_input(asked),
        Some(event::Payload::ScrollCanvasPage(asked)) => return answer_scroll(asked),
        _ => return,
    };
    WHOLE.lock().unwrap().push(asked.full_page);
    ASKED.lock().unwrap().push(asked.pane_id.clone());
    let staged = STAGED.lock().unwrap().clone().expect("the test staged an answer");
    // Answered from another thread, as the real shell answers once its web view has drawn.
    std::thread::spawn(move || {
        let taken = match staged {
            Staged::Picture(png) => CanvasScreenshotTaken {
                asked: asked.asked,
                screenshot: Some(CanvasScreenshot {
                    png: png.to_vec(),
                    width_px: 8,
                    height_px: 6,
                    ..CanvasScreenshot::default()
                }),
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

/// Takes a click, and refuses anything else as a shown Zeno refuses it all.
fn answer_input(asked: GiveInput) {
    std::thread::spawn(move || {
        let input = asked.input.and_then(|sent| sent.input);
        let answer = match input {
            Some(send_input::Input::Click(_)) => InputAnswered {
                asked: asked.asked,
                given: Some(InputGiven { took: "Sidebar".into(), menu: Vec::new() }),
                refusal: String::new(),
            },
            _ => InputAnswered {
                asked: asked.asked,
                refusal: if asked.window_named { "named" } else { "not headless" }.into(),
                ..InputAnswered::default()
            },
        };
        zeno::dispatch(&Request::new(request::Payload::InputAnswered(answer)).encode_to_vec());
    });
}

/// Finds nothing any selector names, and is at 1200 of 5020 px whatever else it is asked.
fn answer_scroll(asked: ScrollCanvasPage) {
    std::thread::spawn(move || {
        SCROLLED.lock().unwrap().push(asked.target.clone());
        let answer = match asked.target {
            Some(Target::Selector(_)) => CanvasScrollAnswered {
                asked: asked.asked,
                refusal: "nothing on the page matches".into(),
                ..Default::default()
            },
            _ => CanvasScrollAnswered {
                asked: asked.asked,
                scrolled: Some(CanvasScrolled {
                    y_css_px: 1200.0,
                    height_css_px: 5020.0,
                    visible_css_px: 700.0,
                }),
                refusal: String::new(),
            },
        };
        zeno::dispatch(
            &Request::new(request::Payload::CanvasScrollAnswered(answer)).encode_to_vec(),
        );
    });
}

fn answer_window(asked: u64, window: String) {
    ASKED.lock().unwrap().push(window);
    let staged = STAGED.lock().unwrap().clone().expect("the test staged an answer");
    std::thread::spawn(move || {
        let taken = match staged {
            Staged::Picture(png) => WindowScreenshotTaken {
                asked,
                screenshot: Some(WindowScreenshot {
                    png: png.to_vec(),
                    width_px: 1600,
                    height_px: 1200,
                    width_points: 800.0,
                    height_points: 600.0,
                }),
                refusal: String::new(),
            },
            Staged::Refusal(why) => {
                WindowScreenshotTaken { asked, refusal: why.into(), ..Default::default() }
            }
        };
        let request = Request::new(request::Payload::WindowScreenshotTaken(taken));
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

    WHOLE.lock().unwrap().clear();
    assert!(!picture(from_socket(screenshot(&canvas), "")).full_page);
    let whole = ScreenshotCanvas { pane_id: canvas.clone(), full_page: true, ..Default::default() };
    assert!(picture(from_socket(request::Payload::ScreenshotCanvas(whole), "")).full_page);
    assert_eq!(*WHOLE.lock().unwrap(), [false, true]);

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
                zeno_api::ScreenshotCanvas { pane: pane.into(), full_page: true },
            )),
        }))
    };

    stage(Staged::Picture(PNG));
    WHOLE.lock().unwrap().clear();
    let shot = ask(&canvas);
    assert_eq!(*WHOLE.lock().unwrap(), [true]);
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

#[test]
fn a_canvas_scrolls_for_the_cli_and_for_a_program() {
    let _turn = zeno::testing::fresh_session();
    SCROLLED.lock().unwrap().clear();
    zeno::ffi::zeno_set_event_callback(Some(shell));
    let daemon = Daemon::start_built();
    let opener = start(&daemon.zeno_config());
    let canvas = made(answer(open(&opener, false), &opener)).pane_id;
    let scroll = |pane: &str, to: &str, by_pages| {
        request::Payload::ScrollCanvas(ScrollCanvas {
            pane_id: pane.into(),
            to: to.into(),
            by_pages,
            ..ScrollCanvas::default()
        })
    };

    let response::Payload::CanvasScrolled(at) =
        from_socket(scroll(&canvas, "", Some(1.5)), &opener)
    else {
        panic!("expected to hear where the page is");
    };
    assert_eq!((at.y_css_px, at.height_css_px, at.visible_css_px), (1200.0, 5020.0, 700.0));
    // With no pane named, the canvas the asking pane opened.
    assert_eq!(
        refusal(from_socket(scroll("", "#nowhere", None), &opener)),
        "nothing on the page matches"
    );

    let ask =
        |to: &str| {
            daemon.api().ask(zeno_api::request::Request::Pane(zeno_api::PaneRequest {
                request: Some(zeno_api::pane_request::Request::ScrollCanvas(
                    zeno_api::ScrollCanvas { pane: canvas.clone(), to: to.into(), by_pages: None },
                )),
            }))
        };
    let scrolled = ask("40");
    let Some(zeno_api::answer::Detail::CanvasScrolled(at)) = &scrolled.answer.detail else {
        panic!("the answer did not say where the page is: {:?}", scrolled.answer);
    };
    assert_eq!((at.y_css_px, at.height_css_px, at.visible_css_px), (1200.0, 5020.0, 700.0));
    let refused = ask("#nowhere");
    assert_eq!(refused.outcome(), zeno_api::Outcome::Refused);
    assert_eq!(refused.answer.reason, "nothing on the page matches");
    let nowhere = || Some(Target::Selector("#nowhere".into()));
    assert_eq!(
        *SCROLLED.lock().unwrap(),
        [Some(Target::Pages(1.5)), nowhere(), Some(Target::YCssPx(40.0)), nowhere()]
    );

    // Refused before the shell is asked.
    for (pane, to, by_pages) in
        [(&canvas, "", None), (&canvas, "top", Some(1.0)), (&opener, "top", None)]
    {
        refusal(from_socket(scroll(pane, to, by_pages), ""));
    }
    let forged = request::Payload::CanvasScrollAnswered(CanvasScrollAnswered::default());
    assert!(refusal(from_socket(forged, &opener)).contains("said by the window that draws"));
    let from_window = refusal(answer(scroll(&canvas, "top", None), ""));
    assert!(from_window.contains("from outside the window"), "{from_window}");
    assert_eq!(SCROLLED.lock().unwrap().len(), 4);
    zeno::ffi::zeno_set_event_callback(None);
}

/// Of the window the asking pane is in, or the one named, from the CLI and from a program through
/// the workstation's daemon alike.
#[test]
fn a_whole_window_is_pictured_for_the_cli_and_for_a_program() {
    let _turn = quiet_session();
    ASKED.lock().unwrap().clear();
    let daemon = Daemon::start_built();
    let tab = one_window(&daemon, &daemon.zeno_config());
    until_workspace(&mut daemon.connect(), "the daemon to hold the window", |workspace| {
        tabs_of(workspace, "window-1") == [tab.clone()]
    });
    let opener = keyboard_in("window-1").expect("the window's keyboard is on a pane");
    zeno::ffi::zeno_set_event_callback(Some(shell));
    let whole = || request::Payload::ScreenshotWindow(ScreenshotWindow {});

    stage(Staged::Picture(PNG));
    let response::Payload::WindowScreenshot(shot) = from_socket(whole(), &opener) else {
        panic!("expected the window's picture");
    };
    assert_eq!((shot.png.as_slice(), shot.width_px, shot.height_points), (PNG, 1600, 600.0));
    assert_eq!(*ASKED.lock().unwrap(), ["window-1"]);

    let elsewhere = Request::new(whole()).for_window("window-9");
    let reply = zeno::dispatch_from_socket(&elsewhere.encode_to_vec());
    let reply = Response::decode(reply.as_slice()).unwrap().payload.unwrap();
    assert!(refusal(reply).contains("window-9"));

    let forged = WindowScreenshotTaken { asked: 1, ..Default::default() };
    let forged = refusal(from_socket(request::Payload::WindowScreenshotTaken(forged), &opener));
    assert!(forged.contains("sent by the window itself"), "{forged}");
    let from_window = refusal(answer(whole(), ""));
    assert!(from_window.contains("from outside the window"), "{from_window}");

    let ask = |window: &str| {
        daemon.api().ask(zeno_api::request::Request::Workspace(zeno_api::WorkspaceRequest {
            request: Some(zeno_api::workspace_request::Request::ScreenshotWindow(
                zeno_api::workspace_request::ScreenshotWindow { window: window.into() },
            )),
        }))
    };
    let shot = ask("window-1");
    assert_eq!(shot.outcome(), zeno_api::Outcome::Done, "{:?}", shot.answer);
    let Some(zeno_api::answer::Detail::WindowScreenshot(taken)) = &shot.answer.detail else {
        panic!("the answer carried no picture: {:?}", shot.answer);
    };
    assert_eq!((taken.png.as_slice(), taken.width_points), (PNG, 800.0));

    stage(Staged::Refusal("the window is minimized"));
    let refused = ask("window-1");
    assert_eq!(refused.outcome(), zeno_api::Outcome::Refused);
    assert_eq!(refused.answer.reason, "the window is minimized");
    let gone = ask("window-9");
    assert_eq!(gone.answer.refusal(), zeno_api::Refusal::NotFound, "{:?}", gone.answer);
    assert_eq!(*ASKED.lock().unwrap(), ["window-1"; 3]);
    zeno::ffi::zeno_set_event_callback(None);
}

#[test]
fn input_reaches_the_window_and_what_came_of_it_reaches_whoever_sent_it() {
    let _turn = zeno::testing::fresh_session();
    zeno::ffi::zeno_set_event_callback(Some(shell));
    let daemon = Daemon::start_built();
    let pane = start(&daemon.zeno_config());
    let send = |input| request::Payload::SendInput(SendInput { input: Some(input) });
    let click = || send(send_input::Input::Click(InputClick::default()));

    let response::Payload::InputGiven(given) = from_socket(click(), &pane) else {
        panic!("expected to hear what took the click");
    };
    assert_eq!(given.took, "Sidebar");
    let typed = send(send_input::Input::Text("hello".into()));
    assert_eq!(refusal(from_socket(typed.clone(), &pane)), "not headless");
    let named = Request::new(typed).for_window(format!("pid-{}", std::process::id()));
    let named = zeno::dispatch_from_socket(&named.encode_to_vec());
    let named = Response::decode(named.as_slice()).unwrap().payload.unwrap();
    assert_eq!(refusal(named), "named");

    let forged = request::Payload::InputAnswered(InputAnswered { asked: 1, ..Default::default() });
    assert!(refusal(from_socket(forged, &pane)).contains("said by the window it went to"));
    assert!(refusal(answer(click(), "")).contains("from outside the window"));
    zeno::ffi::zeno_set_event_callback(None);
}
