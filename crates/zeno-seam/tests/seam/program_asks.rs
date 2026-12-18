//! What a plugin or an API client asks of the window through its daemon: a URL canvas's page
//! moved, and a page opened in the browser, forwarded first when it is on an SSH machine.

use std::sync::Mutex;

use prost::Message;
use zeno::proto::{
    CanvasDocument, CanvasKind, CanvasStep, CanvasStepRequested, Event, OpenCanvas,
    OpenUrlRequested, event, request,
};
use zeno_api::{Outcome, Refusal};
use zeno_harness::Daemon;

use crate::canvas::{answer, document, made, open, start};
use crate::ssh_latency::Machines;

static OPENED: Mutex<Vec<(String, OpenUrlRequested)>> = Mutex::new(Vec::new());
static STEPPED: Mutex<Vec<CanvasStepRequested>> = Mutex::new(Vec::new());

extern "C" fn shell(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this callback, per
    // include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    match event.payload {
        Some(event::Payload::OpenUrlRequested(asked)) => {
            OPENED.lock().unwrap().push((event.window, asked));
        }
        Some(event::Payload::CanvasStepRequested(asked)) => STEPPED.lock().unwrap().push(asked),
        _ => {}
    }
}

fn watch() {
    OPENED.lock().unwrap().clear();
    STEPPED.lock().unwrap().clear();
    zeno::ffi::zeno_set_event_callback(Some(shell));
}

fn open_url(daemon: &Daemon, url: &str) -> zeno_api::Answer {
    let open = zeno_api::OpenUrl { url: url.into() };
    let asked = daemon.api().ask(zeno_api::request::Request::Api(zeno_api::ApiRequest {
        request: Some(zeno_api::api_request::Request::OpenUrl(open)),
    }));
    asked.answer
}

fn reload(daemon: &Daemon, pane: &str) -> zeno_api::Answer {
    let step = zeno_api::navigate_canvas::Step::Reload.into();
    let navigate = zeno_api::NavigateCanvas { pane: pane.into(), step };
    let asked = daemon.api().ask(zeno_api::request::Request::Pane(zeno_api::PaneRequest {
        request: Some(zeno_api::pane_request::Request::NavigateCanvas(navigate)),
    }));
    asked.answer
}

#[test]
fn a_program_moves_a_canvas_and_opens_a_page_through_the_window() {
    let _turn = zeno::testing::fresh_session();
    watch();
    let daemon = Daemon::start_built();
    let first = start(&daemon.zeno_config());
    let request::Payload::OpenCanvas(canvas) = open(&first, false) else { unreachable!() };
    let url = CanvasDocument { kind: CanvasKind::Url.into(), ..document(b"https://example.com/") };
    let canvas = OpenCanvas { document: Some(url), ..canvas };
    let web = made(answer(request::Payload::OpenCanvas(canvas), &first)).pane_id;

    let reloaded = reload(&daemon, &web);
    assert_eq!(reloaded.outcome(), Outcome::Done, "{reloaded:?}");
    {
        let stepped = STEPPED.lock().unwrap();
        assert_eq!(stepped.len(), 1);
        assert_eq!((&stepped[0].pane_id, stepped[0].step()), (&web, CanvasStep::Reload));
    }

    for _ in 0..zeno_core::open_url::MAX_OPENS_PER_SOURCE {
        let opened = open_url(&daemon, "https://example.com/docs?token=secret");
        assert_eq!(opened.outcome(), Outcome::Done, "{opened:?}");
    }
    let limited = open_url(&daemon, "https://example.com/docs?token=secret");
    assert_eq!(limited.refusal(), Refusal::Limit, "{limited:?}");
    assert!(!limited.reason.contains("secret"));
    let opened = OPENED.lock().unwrap();
    assert_eq!(opened.len(), zeno_core::open_url::MAX_OPENS_PER_SOURCE);
    let (window, asked) = &opened[0];
    assert!(!window.is_empty(), "the event is for the open window");
    assert_eq!(asked.url, "https://example.com/docs?token=secret");
    assert!(asked.pane_id.is_empty(), "a program has no pane");
    assert!(!asked.source.is_empty() && !asked.source.contains('@'), "{}", asked.source);
    drop(opened);
    zeno::ffi::zeno_set_event_callback(None);
}

#[test]
fn a_page_on_an_ssh_machines_loopback_is_forwarded_once_and_kept() {
    let _turn = zeno::testing::fresh_session();
    let machines = Machines::start("");
    watch();
    // A port of this test's own: other tests on this machine may listen on a well-known one.
    let unused = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = unused.local_addr().unwrap().port();
    drop(unused);
    let url = format!("http://localhost:{port}/app");
    for _ in 0..2 {
        let opened = open_url(machines.far(), &url);
        assert_eq!(opened.outcome(), Outcome::Done, "{opened:?}");
    }
    let opened = OPENED.lock().unwrap();
    let ports: Vec<u16> = opened
        .iter()
        .map(|(_, asked)| {
            assert!(asked.source.ends_with("@devenv"), "{}", asked.source);
            let rest = asked.url.strip_prefix("http://localhost:").expect("the host is kept");
            rest.strip_suffix("/app").expect("the path is kept").parse().unwrap()
        })
        .collect();
    assert_eq!(ports.len(), 2);
    assert_eq!(ports[0], ports[1], "the second open shares the first one's forward");
    let here = (std::net::Ipv4Addr::LOCALHOST, ports[0]);
    assert!(std::net::TcpStream::connect(here).is_ok(), "the forward stays open");
    drop(opened);
    zeno::ffi::zeno_set_event_callback(None);
}
