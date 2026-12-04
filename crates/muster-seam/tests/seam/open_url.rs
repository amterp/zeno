//! `OpenUrl` across the seam: strict `http`/`https` validation, window targeting, source-pane
//! attribution, `OpenUrlRequested` event emission, and privacy-safe run logging.

use std::sync::Mutex;

use muster::proto::{
    Event, OpenUrl, OpenUrlRequested, OpenWindow, ReadWindow, Request, Response, Startup, event,
    request, response,
};
use muster_harness::requests::{create, in_new_tab, make};
use muster_harness::{Daemon, until, until_some};
use prost::Message;

static OPENED: Mutex<Vec<(String, OpenUrlRequested)>> = Mutex::new(Vec::new());

extern "C" fn capture(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this callback, per
    // include/muster.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    if let Some(event::Payload::OpenUrlRequested(asked)) = event.payload {
        OPENED.lock().expect("event log poisoned").push((event.window, asked));
    }
}

fn dispatch_socket(request: &Request) -> Response {
    let bytes = muster::dispatch_from_socket(&request.encode_to_vec());
    Response::decode(bytes.as_slice()).expect("core always returns a valid Response")
}

#[test]
fn open_url_validates_emits_event_and_logs_origin_without_query_secrets() {
    let _turn = muster::testing::fresh_session();
    OPENED.lock().unwrap().clear();
    muster::ffi::muster_set_event_callback(Some(capture));

    let daemon = Daemon::start_built();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let log = daemon.root().join("run.jsonl");

    let start = dispatch_socket(&Request {
        payload: Some(request::Payload::Startup(Startup {
            config_path: daemon.muster_config().to_string_lossy().into_owned(),
            log_path: log.to_string_lossy().into_owned(),
            ..Startup::default()
        })),
        ..Request::default()
    });
    assert!(matches!(start.payload, Some(response::Payload::Ok(_))), "{start:?}");

    let opened_win = dispatch_socket(&Request {
        payload: Some(request::Payload::OpenWindow(OpenWindow::default())),
        ..Request::default()
    });
    assert!(matches!(opened_win.payload, Some(response::Payload::Opened(_))), "{opened_win:?}");

    // Wait until the pane reaches the window mirror so `from_pane` resolves its source label.
    until(
        "p1 to reach the window mirror",
        || {
            let reply = dispatch_socket(&Request {
                payload: Some(request::Payload::ReadWindow(ReadWindow::default())),
                ..Request::default()
            });
            matches!(
                reply.payload,
                Some(response::Payload::Window(window))
                    if window.daemons.iter().any(|d| d.panes > 0)
            )
        },
        || "window mirror still empty".to_string(),
    );

    let secret = "oauth_secret_token_98765";
    let reply = dispatch_socket(&Request {
        payload: Some(request::Payload::OpenUrl(OpenUrl {
            url: format!("HTTPS://GitHub.com/login/oauth?code={secret}#frag"),
        })),
        from_pane: "p1".to_string(),
        ..Request::default()
    });
    assert!(matches!(reply.payload, Some(response::Payload::Ok(_))), "{reply:?}");

    let events = OPENED.lock().unwrap().clone();
    assert_eq!(events.len(), 1);
    let (window_name, asked) = &events[0];
    assert!(!window_name.is_empty());
    assert_eq!(asked.url, format!("https://GitHub.com/login/oauth?code={secret}#frag"));
    assert_eq!(asked.origin, "https://github.com");
    assert_eq!(asked.pane_id, "p1");
    assert!(!asked.source.is_empty());

    // Refused URLs never emit an event and never echo raw paths/tokens into the run log.
    for bad in [
        "file:///etc/passwd",
        "/etc/passwd",
        "javascript:alert(1)",
        "ssh://user@host",
        "https://good.com@evil.test/steal?k=supersecret",
        "https://example.com/\nheader",
    ] {
        let refused = dispatch_socket(&Request {
            payload: Some(request::Payload::OpenUrl(OpenUrl { url: bad.to_string() })),
            from_pane: "p1".to_string(),
            ..Request::default()
        });
        assert!(
            matches!(refused.payload, Some(response::Payload::Failure(_))),
            "expected refusal for {bad:?}, got {refused:?}"
        );
    }
    assert_eq!(OPENED.lock().unwrap().len(), 1, "refused URLs must not emit OpenUrlRequested");

    let log_text = until_some("open_url.opened in run.jsonl", || {
        let content = std::fs::read_to_string(&log).ok()?;
        (content.contains("\"open_url.opened\"") && content.contains("\"open_url.refused\""))
            .then_some(content)
    });
    assert!(log_text.contains("\"origin\":\"https://github.com\""), "{log_text}");
    assert!(log_text.contains("\"host\":\"github.com\""), "{log_text}");
    assert!(!log_text.contains(secret), "run log leaked URL query secret: {log_text}");
    assert!(!log_text.contains("supersecret"), "run log leaked refused URL secret: {log_text}");

    muster::ffi::muster_set_event_callback(None);
}
