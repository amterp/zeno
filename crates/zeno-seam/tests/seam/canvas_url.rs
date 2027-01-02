//! A URL canvas: the one canvas whose page is the web's. It loads only under
//! `canvas_policy = "unrestricted"`, a program may be kept from making one with `open_urls`,
//! and it gets none of what a page written here gets.

use std::sync::Mutex;

use prost::Message;
use zeno::proto::{
    CanvasDocument, CanvasForward, CanvasForwarded, CanvasKeyTarget, CanvasKind, CanvasNavigate,
    CanvasStep, CanvasStepRequested, ClosePane, Event, KeyDown, KeyEvent, OpenCanvas, OpenWindow,
    ReloadConfig, Request, Response, RunAction, Startup, WriteCanvas, event, open_canvas, request,
    response,
};
use zeno_harness::Daemon;
use zeno_harness::requests::snapshot;
use zeno_harness::{until, until_some};

use crate::canvas::{answer, document, keyboard, made, open, page, permissions, read, start};
use crate::ssh_latency::Machines;

const DOCS: &[u8] = b"https://example.com/docs?token=abc";

fn url(body: &[u8]) -> CanvasDocument {
    CanvasDocument { kind: CanvasKind::Url.into(), ..document(body) }
}

fn open_url(beside: &str, body: &[u8], take_focus: bool) -> request::Payload {
    let request::Payload::OpenCanvas(open) = open(beside, take_focus) else { unreachable!() };
    request::Payload::OpenCanvas(OpenCanvas { document: Some(url(body)), ..open })
}

fn write_url(pane: &str, body: &[u8]) -> request::Payload {
    request::Payload::WriteCanvas(WriteCanvas {
        pane_id: pane.into(),
        document: Some(url(body)),
        ..WriteCanvas::default()
    })
}

fn refusal(answered: response::Payload) -> String {
    match answered {
        response::Payload::Failure(failure) => failure.reason,
        other => panic!("expected a refusal: {other:?}"),
    }
}

fn from_socket(payload: request::Payload, from: &str) -> response::Payload {
    let mut request = Request::new(payload);
    request.from_pane = from.into();
    let reply = zeno::dispatch_from_socket(&request.encode_to_vec());
    Response::decode(reply.as_slice()).expect("a response").payload.expect("an answer")
}

fn reload(config: &std::path::Path, file: String) {
    std::fs::write(config, file).unwrap();
    let reloaded = answer(request::Payload::ReloadConfig(ReloadConfig::default()), "");
    assert!(matches!(reloaded, response::Payload::Ok(_)), "{reloaded:?}");
}

/// The page answer for a URL canvas is its URL and no page of Zeno's, with the network,
/// navigation and a store that persists, and never the bridge. Any other `canvas_policy`
/// refuses a new one and a write, and turns one already open into a refusal page that holds no
/// URL, until the setting allows it again.
#[test]
fn a_url_canvas_loads_only_under_the_unrestricted_policy() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let config = daemon.zeno_config();
    let base = std::fs::read_to_string(&config).unwrap();
    let opener = start(&config);
    let web = made(answer(open_url(&opener, DOCS, false), &opener)).pane_id;

    let loaded = page(&web);
    assert_eq!(loaded.url.as_bytes(), DOCS);
    assert_eq!(loaded.html, "");
    assert_eq!(loaded.kind(), CanvasKind::Url);
    assert_eq!(permissions(&loaded), [true, true, false, false, true, true]);
    let response::Payload::CanvasRead(original) = answer(read(&web), &opener) else {
        panic!("the URL canvas was not read")
    };
    assert_eq!(original.document.unwrap().body, DOCS, "a read prints the URL as it was given");

    let bad = refusal(answer(write_url(&web, b"file:///etc/hosts"), &opener));
    assert!(bad.starts_with("a URL canvas takes an http:// or https:// URL: "), "{bad}");
    let next = b"http://localhost:3000/";
    assert!(matches!(answer(write_url(&web, next), &opener), response::Payload::CanvasWritten(_)));
    assert_eq!(page(&web).url.as_bytes(), next);

    for mode in ["offline", "no-scripts"] {
        reload(&config, format!("canvas_policy = \"{mode}\"\n{base}"));
        let refused = page(&web);
        assert_eq!(refused.url, "", "{mode}");
        assert_eq!(permissions(&refused), [false; 6], "{mode}");
        assert!(refused.html.contains(&format!("canvas_policy = \"{mode}\"")), "{mode}");
        assert!(!refused.html.contains("localhost"), "the refusal page holds no URL");
        let why = format!("canvas_policy = \"{mode}\" in config.toml allows no URL canvas");
        assert_eq!(refusal(answer(open_url(&opener, DOCS, false), &opener)), why);
        assert_eq!(refusal(answer(write_url(&web, DOCS), &opener)), why);
        assert_eq!(refusal(answer(navigate(&web, CanvasStep::Reload), "")), why);
    }
    reload(&config, base);
    assert_eq!(page(&web).url.as_bytes(), next, "the write under offline never landed");
}

/// `open_urls = "deny"` keeps a program from putting a page from the web on screen, as it keeps
/// one from `zeno open`. It is about programs asking: the window's own requests still pass.
#[test]
fn open_urls_deny_refuses_a_url_canvas_asked_for_over_the_command_socket() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let config = daemon.zeno_config();
    let base = std::fs::read_to_string(&config).unwrap();
    let opener = start(&config);
    let web = made(from_socket(open_url(&opener, DOCS, false), &opener)).pane_id;
    let mut control = daemon.connect();
    let mut policy = || snapshot(&mut control).settings.and_then(|settings| settings.open_urls);

    reload(&config, format!("open_urls = \"deny\"\n{base}"));
    until("open_urls = deny to reach the daemon", || policy() == Some(false), String::new);
    let denied = "open_urls is set to deny in config.toml";
    assert_eq!(refusal(from_socket(open_url(&opener, DOCS, false), &opener)), denied);
    assert_eq!(refusal(from_socket(write_url(&web, b"https://example.org/"), &opener)), denied);
    assert_eq!(page(&web).url.as_bytes(), DOCS, "the one already open still loads");
    assert!(
        matches!(from_socket(open(&opener, false), &opener), response::Payload::Made(_)),
        "a Markdown canvas is not a URL"
    );
    assert!(matches!(
        answer(write_url(&web, b"https://example.org/"), &opener),
        response::Payload::CanvasWritten(_)
    ));

    reload(&config, base);
    until("open_urls = allow to reach the daemon", || policy() == Some(true), String::new);
    assert!(matches!(
        from_socket(write_url(&web, DOCS), &opener),
        response::Payload::CanvasWritten(_)
    ));
}

static STEPS: Mutex<Vec<CanvasStepRequested>> = Mutex::new(Vec::new());

extern "C" fn record_steps(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this callback, per
    // include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    if let Some(event::Payload::CanvasStepRequested(step)) = event.payload {
        STEPS.lock().expect("step log poisoned").push(step);
    }
}

fn navigate(pane: &str, step: CanvasStep) -> request::Payload {
    request::Payload::CanvasNavigate(CanvasNavigate {
        daemon_id: "local".into(),
        pane_id: pane.into(),
        step: step.into(),
    })
}

fn steps() -> Vec<(String, CanvasStep)> {
    std::mem::take(&mut *STEPS.lock().unwrap())
        .into_iter()
        .map(|asked| (asked.pane_id.clone(), asked.step()))
        .collect()
}

/// Each of the four actions reaches the shell as one event naming the canvas, whichever door
/// it came through: the request the strip and the CLI send, the action a menu or the omni bar
/// runs, and ⌘L pressed in the page. Any other pane is told it is not a URL canvas.
#[test]
fn a_step_reaches_the_window_drawing_the_url_canvas_and_no_other_pane() {
    let _turn = zeno::testing::fresh_session();
    STEPS.lock().unwrap().clear();
    zeno::ffi::zeno_set_event_callback(Some(record_steps));
    let daemon = Daemon::start_built();
    let config = daemon.zeno_config();
    let opener = start(&config);
    let web = made(answer(open_url(&opener, DOCS, true), &opener)).pane_id;
    // Opened by the person, so that the URL canvas is the one canvas `opener` opened.
    let notes = made(answer(open(&opener, false), "")).pane_id;
    until_some("the URL canvas to take the keyboard", || (keyboard() == web).then_some(()));

    for step in [CanvasStep::FocusUrl, CanvasStep::Reload, CanvasStep::Back, CanvasStep::Forward] {
        assert!(matches!(answer(navigate(&web, step), ""), response::Payload::Ok(_)));
        assert_eq!(steps(), [(web.clone(), step)]);
    }
    // `zeno canvas reload` with no pane, from the agent that opened the canvas.
    assert!(matches!(
        from_socket(navigate("", CanvasStep::Reload), &opener),
        response::Payload::Ok(_)
    ));
    assert_eq!(steps(), [(web.clone(), CanvasStep::Reload)]);
    // The keyboard's pane, for a menu item that names none.
    assert!(matches!(answer(navigate("", CanvasStep::Back), ""), response::Payload::Ok(_)));
    assert_eq!(steps(), [(web.clone(), CanvasStep::Back)]);

    for (action, step) in [
        ("core.canvas_focus_url", CanvasStep::FocusUrl),
        ("core.canvas_reload", CanvasStep::Reload),
        ("core.canvas_back", CanvasStep::Back),
        ("core.canvas_forward", CanvasStep::Forward),
    ] {
        let run = RunAction { action: action.into(), pane: web.clone(), ..RunAction::default() };
        let ran = answer(request::Payload::RunAction(run), "");
        assert!(matches!(ran, response::Payload::Ok(_)), "{action}: {ran:?}");
        assert_eq!(steps(), [(web.clone(), step)], "{action}");
    }

    let chord = |modifier: &str, key: &str, pane: &str| {
        let down = KeyDown {
            key: Some(KeyEvent {
                action: "press".into(),
                key: key.into(),
                modifiers: vec![modifier.into()],
                ..KeyEvent::default()
            }),
            canvas_target: Some(CanvasKeyTarget {
                daemon_id: "local".into(),
                pane_id: pane.into(),
                ..CanvasKeyTarget::default()
            }),
            ..KeyDown::default()
        };
        match answer(request::Payload::KeyDown(down), "") {
            response::Payload::CanvasKeyHandled(handled) => handled.to_view,
            other => panic!("a canvas key answered {other:?}"),
        }
    };
    assert!(!chord("super", "KeyL", &web), "the core takes the chord, so the page never sees it");
    assert_eq!(steps(), [(web.clone(), CanvasStep::FocusUrl)]);

    let base = std::fs::read_to_string(&config).unwrap();
    reload(&config, format!("{base}\n[keymap]\ncore.canvas_reload = \"ctrl+enter\"\n"));
    assert!(!chord("control", "NumpadEnter", &web), "the keypad's Enter is Enter in a chord");
    assert_eq!(steps(), [(web.clone(), CanvasStep::Reload)]);
    reload(
        &config,
        format!(
            "{base}\n[keymap]\ncore.canvas_reload = \"ctrl+enter\"\n\
             [text]\n\"ctrl+NumpadEnter\" = \"x\"\n"
        ),
    );
    assert!(!chord("control", "NumpadEnter", &web), "text bound to it has no program to go to");
    assert_eq!(steps(), [(web.clone(), CanvasStep::Reload)]);
    reload(
        &config,
        format!(
            "{base}\n[keymap]\ncore.canvas_reload = \"ctrl+enter\"\n\
             core.canvas_forward = \"ctrl+NumpadEnter\"\n"
        ),
    );
    assert!(!chord("control", "NumpadEnter", &web));
    assert_eq!(steps(), [(web.clone(), CanvasStep::Forward)], "a chord of its own wins");
    reload(&config, base);

    // A URL canvas without the keyboard is stepped, and its address field left alone: taking
    // the keyboard there would take it from whatever somebody is typing into.
    let other = made(answer(open_url(&opener, DOCS, false), "")).pane_id;
    let elsewhere = refusal(answer(navigate(&other, CanvasStep::FocusUrl), ""));
    assert!(elsewhere.starts_with("the address field takes the keyboard only"), "{elsewhere}");
    let run = RunAction {
        action: "core.canvas_focus_url".into(),
        pane: other.clone(),
        ..RunAction::default()
    };
    let ran = from_socket(request::Payload::RunAction(run), &opener);
    assert!(matches!(ran, response::Payload::Failure(_)), "{ran:?}");
    assert_eq!(steps(), []);
    assert!(matches!(answer(navigate(&other, CanvasStep::Reload), ""), response::Payload::Ok(_)));
    assert_eq!(steps(), [(other.clone(), CanvasStep::Reload)]);

    for pane in [&notes, &opener] {
        let refused = refusal(answer(navigate(pane, CanvasStep::Reload), ""));
        assert!(refused.ends_with("is not a URL canvas"), "{refused}");
    }
    let unnamed = refusal(answer(navigate(&web, CanvasStep::Unspecified), ""));
    assert_eq!(unnamed, "a canvas step is focus_url, reload, back or forward");
    assert_eq!(steps(), [], "a refused step reaches no window");
    zeno::ffi::zeno_set_event_callback(None);
}

/// Only the window, for the web view drawing the page, asks where a URL canvas loads from. A
/// canvas on this machine loads its URL as it is, loopback included, and any other pane has no
/// page to forward for.
#[test]
fn a_canvas_on_this_machine_forwards_nothing() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let opener = start(&daemon.zeno_config());
    let web = made(answer(open_url(&opener, b"http://localhost:3000/app", false), &opener)).pane_id;
    let forward = |pane: &str, url: &str| {
        request::Payload::CanvasForward(CanvasForward {
            daemon_id: "local".into(),
            pane_id: pane.into(),
            url: url.into(),
            ..CanvasForward::default()
        })
    };
    for url in ["http://localhost:3000/app", "https://example.com/"] {
        let response::Payload::CanvasForwarding(answered) = answer(forward(&web, url), "") else {
            panic!("the forward was not answered")
        };
        assert!(!answered.forwarding);
        assert_eq!(answered.url, url);
    }
    // Refused rather than answered "no forward", which would say its loopback is this machine's.
    let unusable = refusal(answer(forward(&web, "http://somebody@localhost:3000/"), ""));
    assert!(unusable.starts_with("a URL canvas takes an http:// or https:// URL"), "{unusable}");
    let not_one = refusal(answer(forward(&opener, "http://localhost:3000/"), ""));
    assert!(not_one.ends_with("is not a URL canvas"), "{not_one}");
    let program = refusal(from_socket(forward(&web, "http://localhost:3000/"), &opener));
    assert!(program.contains("window"), "{program}");
}

static FORWARDED: Mutex<Vec<CanvasForwarded>> = Mutex::new(Vec::new());

extern "C" fn record_forwards(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this callback, per
    // include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    if let Some(event::Payload::CanvasForwarded(forwarded)) = event.payload {
        FORWARDED.lock().expect("forward log poisoned").push(forwarded);
    }
}

/// Opens a URL canvas on the SSH machine and has its page's port forwarded. Answers the canvas
/// and the port that reaches the page on this machine.
fn a_forwarded_page(page_port: u16) -> (String, u16) {
    let url = format!("http://localhost:{page_port}/");
    let request::Payload::OpenCanvas(mut asked) = open_url("p1devenv00", url.as_bytes(), false)
    else {
        unreachable!()
    };
    let Some(open_canvas::Placement::Beside(beside)) = &mut asked.placement else { unreachable!() };
    beside.daemon_id = "devenv".into();
    let canvas = made(answer(request::Payload::OpenCanvas(asked), "")).pane_id;
    let port = forwarded_port(&canvas, &url);
    (canvas, port)
}

fn forwarded_port(canvas: &str, url: &str) -> u16 {
    forwarded_on("devenv", canvas, url).expect("the page is on the SSH machine")
}

/// The port here that reaches `url` of the canvas's page, or None for a page on this machine.
fn forwarded_on(daemon: &str, canvas: &str, url: &str) -> Option<u16> {
    FORWARDED.lock().unwrap().clear();
    if !starts_forwarding(daemon, canvas, url) {
        return None;
    }
    let forwarded = next_forwarded();
    assert_eq!((forwarded.pane_id.as_str(), forwarded.error.as_str()), (canvas, ""));
    assert_eq!(forwarded.page_id, PAGE_ID);
    let port = forwarded.url.strip_prefix("http://localhost:").expect("the host is kept");
    Some(port.trim_end_matches('/').parse().unwrap())
}

const PAGE_ID: u64 = 7;

fn starts_forwarding(daemon: &str, canvas: &str, url: &str) -> bool {
    let asked = CanvasForward {
        daemon_id: daemon.into(),
        pane_id: canvas.into(),
        url: url.into(),
        page_id: PAGE_ID,
    };
    match answer(request::Payload::CanvasForward(asked), "") {
        response::Payload::CanvasForwarding(answered) => answered.forwarding,
        other => panic!("{other:?}"),
    }
}

fn next_forwarded() -> CanvasForwarded {
    until_some("the canvas's forward", || FORWARDED.lock().unwrap().first().cloned())
}

fn listening(port: u16) -> bool {
    std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).is_ok()
}

/// A canvas here can show what a server on the SSH machine serves. The forward is that machine's,
/// and goes when the page is another machine's or the canvas closes.
#[test]
fn a_canvas_here_shows_the_loopback_of_the_machine_its_document_names() {
    let _turn = zeno::testing::fresh_session();
    let _machines = Machines::start("");
    zeno::ffi::zeno_set_event_callback(Some(record_forwards));
    let unused = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let url = format!("http://localhost:{}/", unused.local_addr().unwrap().port());
    drop(unused);
    let on =
        |machine: &str| CanvasDocument { machine: machine.into(), ..self::url(url.as_bytes()) };
    let write = |pane: &str, document| {
        let pane_id = pane.to_string();
        let asked = WriteCanvas { pane_id, document: Some(document), ..WriteCanvas::default() };
        answer(request::Payload::WriteCanvas(asked), "")
    };

    // The laptop's first pane. The keyboard can be in the other machine's.
    let canvas = made(answer(open_url("p1", url.as_bytes(), false), "")).pane_id;
    let why = refusal(write(&canvas, on("nowhere")));
    assert!(why.contains("not connected to a machine called nowhere"), "{why}");
    let text = CanvasDocument { machine: "devenv".into(), ..document(b"text") };
    let why = refusal(write(&canvas, text));
    assert!(why.contains("only a URL canvas"), "{why}");

    assert!(matches!(write(&canvas, on("devenv")), response::Payload::CanvasWritten(_)));
    let held = answer(read(&canvas), "");
    let response::Payload::CanvasRead(held) = held else { panic!("{held:?}") };
    assert_eq!(held.document.unwrap().machine, "devenv");
    let forwarded = || forwarded_on("laptop", &canvas, &url);
    let port = until_some("the window to hear of the page's machine", forwarded);
    assert!(listening(port));
    assert!(matches!(write(&canvas, on("")), response::Payload::CanvasWritten(_)));
    until("the forward to close with the page", || !listening(port), ());
    assert_eq!(forwarded(), None, "the page is on this machine now");

    // The page leaves while its forward is being made.
    assert!(matches!(write(&canvas, on("devenv")), response::Payload::CanvasWritten(_)));
    FORWARDED.lock().unwrap().clear();
    until(
        "the window to hear of the page's machine",
        || starts_forwarding("laptop", &canvas, &url),
        (),
    );
    assert!(matches!(write(&canvas, on("")), response::Payload::CanvasWritten(_)));
    let late = next_forwarded();
    if late.error.is_empty() {
        let port = late.url.trim_end_matches('/').rsplit_once(':').unwrap().1.parse().unwrap();
        until("the forward that came too late to close", || !listening(port), ());
    }

    assert!(matches!(write(&canvas, on("devenv")), response::Payload::CanvasWritten(_)));
    let port = until_some("the window to hear of the page's machine", forwarded);
    let close = ClosePane { pane_id: canvas.clone(), ..ClosePane::default() };
    let closed = answer(request::Payload::ClosePane(close), "");
    assert!(matches!(closed, response::Payload::Ok(_)), "{closed:?}");
    until("the forward to close with the canvas", || !listening(port), ());
    zeno::ffi::zeno_set_event_callback(None);
}

#[test]
fn turning_url_canvases_off_closes_the_forwards_of_their_pages() {
    let _turn = zeno::testing::fresh_session();
    let machines = Machines::start("");
    zeno::ffi::zeno_set_event_callback(Some(record_forwards));
    // A port of this test's own: other tests on this machine may listen on a well-known one.
    let unused = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let page_port = unused.local_addr().unwrap().port();
    drop(unused);
    let (_, first) = a_forwarded_page(page_port);
    let (second_canvas, second) = a_forwarded_page(page_port);
    assert_ne!(first, second, "each canvas has a forward of its own");
    assert!(listening(first) && listening(second));

    machines.reload("canvas_policy = \"offline\"\n");
    until(
        "the forwards of both pages to close",
        || !listening(first) && !listening(second),
        || format!("{first}: {}, {second}: {}", listening(first), listening(second)),
    );

    machines.reload("");
    let again = forwarded_port(&second_canvas, &format!("http://localhost:{page_port}/"));
    assert!(listening(again), "a page shown again has a forward that works");
    zeno::ffi::zeno_set_event_callback(None);
}

/// The run log says a URL canvas was asked for and by which origin, as it does for `zeno
/// open`, and never holds the URL: a path or a query can carry a secret.
#[test]
fn the_run_log_holds_a_url_canvass_origin_and_never_its_url() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let config = daemon.zeno_config();
    let base = std::fs::read_to_string(&config).unwrap();
    let log = config.with_file_name("canvas-url.jsonl");
    for request in [
        request::Payload::Startup(Startup {
            config_path: config.to_string_lossy().into_owned(),
            log_path: log.to_string_lossy().into_owned(),
            ..Startup::default()
        }),
        request::Payload::OpenWindow(OpenWindow::default()),
    ] {
        let response = answer(request, "");
        assert!(
            matches!(response, response::Payload::Ok(_) | response::Payload::Opened(_)),
            "{response:?}"
        );
    }
    let opener = until_some("the window's first pane", || {
        let pane = keyboard();
        (!pane.is_empty()).then_some(pane)
    });
    let web = made(from_socket(open_url(&opener, DOCS, false), &opener)).pane_id;
    let written = answer(write_url(&web, b"https://example.org/private/path?key=hidden"), &opener);
    assert!(matches!(written, response::Payload::CanvasWritten(_)), "{written:?}");
    assert!(matches!(answer(navigate(&web, CanvasStep::Reload), ""), response::Payload::Ok(_)));
    reload(&config, format!("open_urls = \"deny\"\n{base}"));
    refusal(from_socket(write_url(&web, b"https://example.net/denied?key=hidden"), &opener));
    reload(&config, format!("canvas_policy = \"offline\"\n{base}"));
    refusal(answer(write_url(&web, b"https://example.net/offline?key=hidden"), &opener));

    let text = until_some("the URL canvas's lines in the run log", || {
        let text = std::fs::read_to_string(&log).ok()?;
        (text.contains("\"canvas_url.requested\"")
            && text.matches("\"canvas_url.refused\"").count() >= 2)
            .then_some(text)
    });
    assert!(text.contains("\"origin\":\"https://example.com\""), "{text}");
    assert!(text.contains("\"host\":\"example.org\""), "{text}");
    for secret in ["token=abc", "/docs", "/private/path", "key=hidden", "/denied", "/offline"] {
        assert!(!text.contains(secret), "the run log holds {secret}: {text}");
    }
}
