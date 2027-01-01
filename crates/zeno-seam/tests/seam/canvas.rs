use std::path::Path;
use std::sync::Mutex;

use prost::Message;
use zeno::proto::{
    CanvasChanged, CanvasDocument, CanvasKeyTarget, CanvasKind, CanvasPage, CanvasRendered,
    CanvasScriptError, CanvasScriptErrors, Event, KeyDown, KeyEvent, OpenCanvas, OpenWindow,
    ReadCanvas, ReadWindow, ReloadConfig, ReportCanvasScriptErrors, Request, Response, Startup,
    WriteCanvas, canvas_script_error, event, open_canvas, request, response,
};
use zeno_daemon_proto::{self as daemon_proto, pane_request};
use zeno_harness::Daemon;
use zeno_harness::requests::snapshot;
use zeno_harness::until_some;

#[test]
fn canvas_can_be_written_by_its_opener_and_read_as_original_bytes_or_a_page() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let opener = start(&daemon.zeno_config());
    assert_eq!(keyboard(), opener);

    let made = made(answer(open(&opener, false), &opener));
    assert!(!made.callsign.is_empty());
    assert_eq!(keyboard(), opener);
    let body = b"# New heading\n\n";
    let write = answer(write("", body), &opener);
    assert!(matches!(write, response::Payload::CanvasWritten(written) if written.revision == 2));
    let read = answer(read(&made.callsign), "");
    let response::Payload::CanvasRead(read) = read else { panic!("read returned {read:?}") };
    assert_eq!(read.revision, 2);
    assert_eq!(read.document.unwrap(), document(body));

    let page = answer(
        request::Payload::CanvasPage(CanvasPage {
            pane_id: made.pane_id,
            daemon_id: "local".into(),
        }),
        "",
    );
    let response::Payload::CanvasRendered(page) = page else { panic!("page returned {page:?}") };
    assert_eq!(page.revision, 2);
    assert!(page.html.contains("<h1>New heading</h1>"), "{}", page.html);
    assert_eq!(page.load_schemes, ["zeno-canvas", "data", "blob", "about"]);
    assert_eq!(page.external_link_schemes, ["http", "https", "mailto"]);
    assert_eq!(permissions(&page), [false; 6], "a Markdown page under the default policy");
}

fn report(pane: &str, revision: u64, errors: Vec<CanvasScriptError>) -> request::Payload {
    request::Payload::ReportCanvasScriptErrors(ReportCanvasScriptErrors {
        daemon_id: "local".into(),
        pane_id: pane.into(),
        revision,
        script_errors: Some(CanvasScriptErrors { errors, truncated: false }),
    })
}

fn script_errors(pane: &str) -> Option<CanvasScriptErrors> {
    let read = answer(read(pane), "");
    let response::Payload::CanvasRead(read) = read else { panic!("read returned {read:?}") };
    read.script_errors
}

/// What the window's web view saw go wrong in a page's scripts is kept by the canvas's daemon
/// and comes back from a read, which is how the agent that wrote the page learns of it. Only
/// the window may report: a program on the command socket has no web view to have seen it in.
#[test]
fn a_pages_script_errors_reported_by_the_window_come_back_from_a_read() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let opener = start(&daemon.zeno_config());
    let canvas = made(answer(open_html(&opener, b"<script>let = ;</script>"), &opener)).pane_id;
    let notes = made(answer(open(&opener, false), &opener)).pane_id;
    assert_eq!(script_errors(&canvas), None, "nothing has drawn the page");

    let parse = CanvasScriptError {
        kind: canvas_script_error::Kind::Parse.into(),
        message: "SyntaxError: Unexpected token '='".into(),
        line: 1,
        column: 13,
        source: String::new(),
    };
    // The canvas reaches the window's mirror a moment after the daemon has made it.
    until_some("the window to hold the canvas", || {
        matches!(answer(report(&canvas, 1, vec![parse.clone()]), ""), response::Payload::Ok(_))
            .then_some(())
    });
    assert_eq!(
        script_errors(&canvas),
        Some(CanvasScriptErrors { errors: vec![parse.clone()], truncated: false })
    );

    let mut forged = Request::new(report(&canvas, 1, Vec::new()));
    forged.from_pane = opener.clone();
    let reply = zeno::dispatch_from_socket(&forged.encode_to_vec());
    let reply = Response::decode(reply.as_slice()).unwrap().payload;
    let Some(response::Payload::Failure(refused)) = reply else { panic!("{reply:?}") };
    assert!(refused.reason.starts_with("a canvas page's script errors are reported by"));
    assert_eq!(script_errors(&canvas).map(|kept| kept.errors), Some(vec![parse]));

    for other in [notes.as_str(), opener.as_str()] {
        let refused = answer(report(other, 1, Vec::new()), "");
        let response::Payload::Failure(refused) = refused else { panic!("{refused:?}") };
        assert_eq!(refused.reason, format!("pane {other} is not an HTML canvas"));
    }
}

/// scripts, network, lockdown, bridge, navigation, persistent store.
pub(crate) fn permissions(page: &CanvasRendered) -> [bool; 6] {
    [
        page.scripts_enabled,
        page.allow_network,
        page.lockdown_mode,
        page.bridge_enabled,
        page.allow_navigation,
        page.persistent_store,
    ]
}

/// The page answer carries every row of the policy across the seam, and opening or writing a
/// document that links a remote script says so only where `canvas_policy` blocks it.
#[test]
fn each_canvas_policy_reaches_the_shell_whole_and_decides_the_authors_note() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let config = daemon.zeno_config();
    let base = std::fs::read_to_string(&config).unwrap();
    let opener = start(&config);
    let linked = br#"<script src="https://cdn.example/a.js"></script>"#;
    let html = made(answer(open_html(&opener, linked), &opener));
    assert_eq!(html.note, "", "the default policy loads the script, so there is nothing to say");
    let markdown = made(answer(open(&opener, false), &opener)).pane_id;

    let write_html = |pane: &str| {
        let request::Payload::WriteCanvas(mut write) = write(pane, linked) else { unreachable!() };
        write.document.as_mut().unwrap().kind = CanvasKind::Html.into();
        match answer(request::Payload::WriteCanvas(write), "") {
            response::Payload::CanvasWritten(written) => written.note,
            other => panic!("write returned {other:?}"),
        }
    };
    let rows = [
        ("unrestricted", [true, true, false, true, false, false], false),
        ("offline", [true, false, true, false, false, false], true),
        ("no-scripts", [false; 6], true),
    ];
    for (mode, row, noted) in rows {
        std::fs::write(&config, format!("canvas_policy = \"{mode}\"\n{base}")).unwrap();
        let reloaded = answer(request::Payload::ReloadConfig(ReloadConfig::default()), "");
        assert!(matches!(reloaded, response::Payload::Ok(_)), "{reloaded:?}");
        assert_eq!(permissions(&page(&html.pane_id)), row, "HTML under {mode}");
        assert_eq!(permissions(&page(&markdown)), [false; 6], "Markdown under {mode}");
        let written = write_html(&html.pane_id);
        assert_eq!(written.contains("https://cdn.example/a.js"), noted, "{mode}: {written:?}");
        assert_eq!(written.contains(&format!("\"{mode}\"")), noted, "{mode}: {written:?}");
        let on_open = made(answer(open_html(&opener, linked), &opener)).note;
        assert_eq!(on_open, written, "opening says what writing says under {mode}");
        let request::Payload::WriteCanvas(markdown_write) = write(&markdown, linked) else {
            unreachable!()
        };
        let response::Payload::CanvasWritten(plain) =
            answer(request::Payload::WriteCanvas(markdown_write), "")
        else {
            panic!("the Markdown write was not answered")
        };
        assert_eq!(plain.note, "", "a Markdown document is shown, not run, under {mode}");
    }
}

/// A config file that is refused at launch may have asked for pages that run nothing, as one
/// still carrying `canvas_scripts = false` did, so its HTML canvases get nothing until it reads.
#[test]
fn a_config_refused_at_launch_leaves_an_html_canvas_nothing() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let config = daemon.zeno_config();
    let base = std::fs::read_to_string(&config).unwrap();
    let opener = start(&config);
    let html = made(answer(open_html(&opener, b"<p>Static</p>"), &opener)).pane_id;
    assert!(page(&html).allow_network, "the file that read asked for the default");

    // Launching again in the same session, because a window whose file is refused follows
    // none of the daemons it names and so has no pane there to open a canvas beside.
    std::fs::write(&config, format!("canvas_scripts = false\n{base}")).unwrap();
    let launched = answer(
        request::Payload::Startup(Startup {
            config_path: config.to_string_lossy().into_owned(),
            ..Startup::default()
        }),
        "",
    );
    assert!(matches!(launched, response::Payload::Ok(_)), "{launched:?}");
    assert_eq!(permissions(&page(&html)), [false; 6], "the refused file decides nothing");
}

static RESETS: Mutex<Vec<CanvasChanged>> = Mutex::new(Vec::new());

extern "C" fn record_resets(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this callback, per
    // include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    if let Some(event::Payload::CanvasChanged(changed)) = event.payload
        && changed.reset
    {
        RESETS.lock().expect("reset log poisoned").push(changed);
    }
}

/// Only an HTML page runs its own scripts, and only while `canvas_policy` allows it. Saving a
/// change has the shell fetch each open HTML canvas again, so a page comes under the new
/// setting then rather than at its next write.
#[test]
fn canvas_policy_decides_html_page_scripts_and_reaches_open_canvases_on_save() {
    let _turn = zeno::testing::fresh_session();
    RESETS.lock().unwrap().clear();
    zeno::ffi::zeno_set_event_callback(Some(record_resets));
    let daemon = Daemon::start_built();
    let config = daemon.zeno_config();
    let base = std::fs::read_to_string(&config).unwrap();
    let opener = start(&config);
    let html = made(answer(open_html(&opener, b"<p id=x>Static</p>"), &opener)).pane_id;
    let markdown = made(answer(open(&opener, false), &opener)).pane_id;
    assert!(page(&html).scripts_enabled, "an HTML page runs its scripts by default");
    assert!(!page(&markdown).scripts_enabled, "a Markdown page never does");

    let reload = |file: String| {
        std::fs::write(&config, file).unwrap();
        let reloaded = answer(request::Payload::ReloadConfig(ReloadConfig::default()), "");
        assert!(matches!(reloaded, response::Payload::Ok(_)), "{reloaded:?}");
        std::mem::take(&mut *RESETS.lock().unwrap())
    };
    let resets = reload(format!("canvas_policy = \"no-scripts\"\n{base}"));
    assert_eq!(
        resets.iter().map(|reset| reset.pane_id.as_str()).collect::<Vec<_>>(),
        [html.as_str()],
        "only the HTML canvas renders differently"
    );
    assert_eq!(resets[0].revision, page(&html).revision);
    assert!(!page(&html).scripts_enabled);
    assert!(!page(&markdown).scripts_enabled);

    let unchanged = reload(format!("canvas_policy = \"no-scripts\"\n{base}"));
    assert!(unchanged.is_empty(), "a save that changes nothing refetches nothing: {unchanged:?}");
    assert_eq!(reload(base).len(), 1, "the default again refetches the HTML canvas");
    assert!(page(&html).scripts_enabled);
    zeno::ffi::zeno_set_event_callback(None);
}

/// ⌘⌫ is bound to bytes for a terminal by default. A canvas has no terminal, and a field in its
/// page wants the chord to delete the line, so a canvas with the keyboard gets every key.
#[test]
fn a_canvas_with_the_keyboard_gets_keys_bound_to_terminal_text() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let opener = start(&daemon.zeno_config());
    let canvas = made(answer(open(&opener, true), &opener)).pane_id;
    until_some("the canvas to take the keyboard", || (keyboard() == canvas).then_some(()));

    let press = |pane: &str| {
        let down = KeyDown {
            key: Some(KeyEvent {
                action: "press".into(),
                key: "Backspace".into(),
                modifiers: vec!["super".into()],
                ..KeyEvent::default()
            }),
            canvas_target: Some(CanvasKeyTarget {
                daemon_id: "local".into(),
                pane_id: pane.into(),
            }),
            ..KeyDown::default()
        };
        match answer(request::Payload::KeyDown(down), "") {
            response::Payload::CanvasKeyHandled(handled) => handled.to_view,
            other => panic!("a canvas key answered {other:?}"),
        }
    };
    assert!(press(&canvas), "the web view gets the chord");
    assert!(!press(&opener), "a pane without the keyboard gets nothing");
}

#[test]
fn canvas_tab_refuses_a_source_pane_the_window_no_longer_holds() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let opener = start(&daemon.zeno_config());
    let missing = "pclosedpane";
    let result = answer(
        request::Payload::OpenCanvas(OpenCanvas {
            placement: Some(open_canvas::Placement::NewTab(open_canvas::NewTab {
                pane_id: missing.into(),
                ..open_canvas::NewTab::default()
            })),
            document: Some(document(b"report")),
            ..OpenCanvas::default()
        }),
        &opener,
    );
    let response::Payload::Failure(failure) = result else { panic!("{result:?}") };
    assert!(failure.reason.contains(missing), "{}", failure.reason);
    assert_eq!(snapshot(&mut daemon.connect()).panes.len(), 1);
}

#[test]
fn canvas_write_with_a_lost_answer_is_unanswered_and_lands_once() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let relay = daemon.hanging_up_before_answers_where(|asked| {
        matches!(
            asked.service,
            Some(daemon_proto::request::Service::Pane(daemon_proto::PaneRequest {
                request: Some(pane_request::Request::WriteCanvas(_)),
            }))
        )
    });
    let opener = start(&relay.zeno_config());
    let made = made(answer(open(&opener, false), &opener));
    let reply = answer(write("", b"might have landed"), &opener);
    assert!(matches!(reply, response::Payload::Unanswered(_)), "{reply:?}");

    let held = snapshot(&mut daemon.connect())
        .panes
        .into_iter()
        .find(|pane| pane.pane == made.pane_id)
        .expect("the canvas stayed open");
    assert_eq!(
        held.canvas().unwrap().revision,
        2,
        "a second write would have advanced the revision"
    );
}

pub(crate) fn open(beside: &str, take_focus: bool) -> request::Payload {
    request::Payload::OpenCanvas(OpenCanvas {
        placement: Some(open_canvas::Placement::Beside(open_canvas::Beside {
            pane_id: beside.into(),
            side: "right".into(),
            ratio: 0.5,
            ..open_canvas::Beside::default()
        })),
        document: Some(document(b"original")),
        take_focus,
        ..OpenCanvas::default()
    })
}

fn open_html(beside: &str, body: &[u8]) -> request::Payload {
    let request::Payload::OpenCanvas(mut open) = open(beside, false) else { unreachable!() };
    open.document = Some(CanvasDocument { kind: CanvasKind::Html.into(), ..document(body) });
    request::Payload::OpenCanvas(open)
}

pub(crate) fn page(canvas: &str) -> CanvasRendered {
    let answered = answer(
        request::Payload::CanvasPage(CanvasPage {
            pane_id: canvas.into(),
            daemon_id: "local".into(),
        }),
        "",
    );
    let response::Payload::CanvasRendered(rendered) = answered else {
        panic!("page returned {answered:?}")
    };
    rendered
}

pub(crate) fn write(pane: &str, body: &[u8]) -> request::Payload {
    request::Payload::WriteCanvas(WriteCanvas {
        pane_id: pane.into(),
        document: Some(document(body)),
        ..WriteCanvas::default()
    })
}

pub(crate) fn read(pane: &str) -> request::Payload {
    request::Payload::ReadCanvas(ReadCanvas { pane_id: pane.into(), ..ReadCanvas::default() })
}

pub(crate) fn document(body: &[u8]) -> CanvasDocument {
    CanvasDocument {
        kind: CanvasKind::Markdown.into(),
        body: body.to_vec(),
        title: "Report".into(),
        ..CanvasDocument::default()
    }
}

pub(crate) fn keyboard() -> String {
    let response::Payload::Window(window) =
        answer(request::Payload::ReadWindow(ReadWindow::default()), "")
    else {
        panic!("the window did not answer")
    };
    window.view.map_or_else(String::new, |view| view.keyboard_pane_id)
}

pub(crate) fn made(response: response::Payload) -> zeno::proto::Made {
    let response::Payload::Made(made) = response else { panic!("open returned {response:?}") };
    made
}

pub(crate) fn start(config: &Path) -> String {
    start_serving(config, Path::new(""))
}

/// As `start`, for a test that also asks over the command socket.
pub(crate) fn start_serving(config: &Path, command_socket: &Path) -> String {
    for request in [
        request::Payload::Startup(Startup {
            config_path: config.to_string_lossy().into_owned(),
            command_socket_path: command_socket.to_string_lossy().into_owned(),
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
    until_some("the window to have its first terminal pane", || {
        let pane = keyboard();
        (!pane.is_empty()).then_some(pane)
    })
}

pub(crate) fn answer(payload: request::Payload, from: &str) -> response::Payload {
    let mut request = Request::new(payload);
    request.from_pane = from.into();
    let reply = zeno::dispatch(&request.encode_to_vec());
    Response::decode(reply.as_slice()).expect("a response").payload.expect("an answer")
}
