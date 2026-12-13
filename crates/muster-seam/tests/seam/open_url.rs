//! `OpenUrl` across the seam: strict `http`/`https` validation, window targeting, source-pane
//! attribution, `OpenUrlRequested` event emission, rate limiting, and privacy-safe run logging.

use std::path::Path;
use std::sync::Mutex;

use muster::proto::{
    Event, OpenPanePort, OpenUrl, OpenUrlRequested, OpenWindow, ReadWindow, Request, Response,
    Startup, event, request, response,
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

fn start_window(daemon: &Daemon, log: &Path) {
    start_window_with_config(&daemon.muster_config(), log);
}

fn start_window_with_config(config_path: &Path, log: &Path) {
    let start = dispatch_socket(&Request {
        payload: Some(request::Payload::Startup(Startup {
            config_path: config_path.to_string_lossy().into_owned(),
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
}

#[test]
fn open_url_validates_emits_event_and_logs_origin_without_query_secrets() {
    let _turn = muster::testing::fresh_session();
    OPENED.lock().unwrap().clear();
    muster::ffi::muster_set_event_callback(Some(capture));

    let daemon = Daemon::start_built();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let log = daemon.root().join("run.jsonl");
    start_window(&daemon, &log);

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

    for bad in [
        "file:///etc/passwd",
        "/etc/passwd",
        "javascript:alert(1)",
        "ssh://user@host",
        "https://good.com@evil.test/steal?k=supersecret",
        "https://example.com/\nheader",
        "http://127.1/",
        "https://example.123/",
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

    let log_text = until_some("open_url events in run.jsonl", || {
        let content = std::fs::read_to_string(&log).ok()?;
        (content.contains("\"open_url.requested\"") && content.contains("\"open_url.refused\""))
            .then_some(content)
    });
    assert!(log_text.contains("\"origin\":\"https://github.com\""), "{log_text}");
    assert!(log_text.contains("\"host\":\"github.com\""), "{log_text}");
    assert!(!log_text.contains(secret), "run log leaked URL query secret: {log_text}");
    assert!(!log_text.contains("supersecret"), "run log leaked refused URL secret: {log_text}");

    muster::ffi::muster_set_event_callback(None);
}

#[test]
fn open_url_ignores_unknown_pane_and_enforces_rate_limit() {
    let _turn = muster::testing::fresh_session();
    OPENED.lock().unwrap().clear();
    muster::ffi::muster_set_event_callback(Some(capture));

    let daemon = Daemon::start_built();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let log = daemon.root().join("run.jsonl");
    start_window(&daemon, &log);

    // Unknown caller-supplied MUSTER_PANE string must not be echoed into the notice source.
    let unknown_pane = dispatch_socket(&Request {
        payload: Some(request::Payload::OpenUrl(OpenUrl {
            url: "http://localhost:38123/docs".to_string(),
        })),
        from_pane: "accounts.google.com".to_string(),
        ..Request::default()
    });
    assert!(matches!(unknown_pane.payload, Some(response::Payload::Ok(_))), "{unknown_pane:?}");
    {
        let events = OPENED.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].1.url, "http://localhost:38123/docs");
        assert!(
            events[0].1.source.is_empty(),
            "unknown from_pane echoed into source: {:?}",
            events[0].1.source
        );
    }

    // Exhausting the per-pane rate limit refuses excess opens and logs open_url.throttled.
    for i in 0..muster_core::open_url::MAX_OPENS_PER_SOURCE {
        let ok = dispatch_socket(&Request {
            payload: Some(request::Payload::OpenUrl(OpenUrl {
                url: format!("https://example.com/step/{i}"),
            })),
            from_pane: "p1".to_string(),
            ..Request::default()
        });
        assert!(matches!(ok.payload, Some(response::Payload::Ok(_))), "{ok:?}");
    }
    let throttled = dispatch_socket(&Request {
        payload: Some(request::Payload::OpenUrl(OpenUrl {
            url: "https://example.com/too-many".to_string(),
        })),
        from_pane: "p1".to_string(),
        ..Request::default()
    });
    assert!(
        matches!(throttled.payload, Some(response::Payload::Failure(_))),
        "expected rate-limit refusal, got {throttled:?}"
    );

    let log_text = until_some("open_url.throttled in run.jsonl", || {
        let content = std::fs::read_to_string(&log).ok()?;
        content.contains("\"open_url.throttled\"").then_some(content)
    });
    assert!(log_text.contains("\"scope\":\"pane\""), "{log_text}");

    muster::ffi::muster_set_event_callback(None);
}

#[test]
fn open_urls_deny_refuses_opens_until_reloaded_to_allow() {
    let _turn = muster::testing::fresh_session();
    OPENED.lock().unwrap().clear();
    muster::ffi::muster_set_event_callback(Some(capture));

    let daemon = Daemon::start_built();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let config_path = daemon.muster_config();
    let base_config = std::fs::read_to_string(&config_path).unwrap();
    std::fs::write(&config_path, format!("open_urls = \"deny\"\n{base_config}")).unwrap();

    let log = daemon.root().join("run.jsonl");
    start_window_with_config(&config_path, &log);

    let refused = dispatch_socket(&Request {
        payload: Some(request::Payload::OpenUrl(OpenUrl {
            url: "https://example.com/blocked".to_string(),
        })),
        from_pane: "p1".to_string(),
        ..Request::default()
    });
    assert!(
        matches!(refused.payload, Some(response::Payload::Failure(ref f)) if f.reason.contains("open_urls")),
        "expected open_urls refusal, got {refused:?}"
    );
    assert!(OPENED.lock().unwrap().is_empty(), "denied open must not emit OpenUrlRequested");

    let log_text = until_some("open_url.refused in run.jsonl", || {
        let content = std::fs::read_to_string(&log).ok()?;
        content.contains("\"open_url.refused\"").then_some(content)
    });
    assert!(log_text.contains("open_urls is set to deny"), "{log_text}");

    // Reloading with `open_urls = "allow"` takes effect without restarting.
    std::fs::write(&config_path, format!("open_urls = \"allow\"\n{base_config}")).unwrap();
    let reload = dispatch_socket(&Request {
        payload: Some(request::Payload::ReloadConfig(muster::proto::ReloadConfig::default())),
        ..Request::default()
    });
    assert!(matches!(reload.payload, Some(response::Payload::Ok(_))), "{reload:?}");

    let allowed = dispatch_socket(&Request {
        payload: Some(request::Payload::OpenUrl(OpenUrl {
            url: "http://localhost:38123/allowed".to_string(),
        })),
        from_pane: "p1".to_string(),
        ..Request::default()
    });
    assert!(matches!(allowed.payload, Some(response::Payload::Ok(_))), "{allowed:?}");
    let events = OPENED.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].1.url, "http://localhost:38123/allowed");
    drop(events);

    muster::ffi::muster_set_event_callback(None);
}

/// Opening a port a local pane listens on: the window opens the browser itself and answers with
/// the URL, which reaches the port from the pane too.
#[test]
fn a_local_panes_port_is_opened_by_the_window() {
    let _turn = muster::testing::fresh_session();
    let answer = open_a_listening_panes_port("");
    let Some(response::Payload::PanePortOpened(opened)) = answer.payload else {
        panic!("the port was not opened: {answer:?}");
    };
    assert!(opened.url.starts_with("http://127.0.0.1:"), "{}", opened.url);
    assert!(opened.reachable_from_asker, "a local pane reaches its own port");
    let asked: Vec<String> =
        OPENED.lock().unwrap().iter().map(|(_, open)| open.url.clone()).collect();
    assert_eq!(asked, [opened.url]);
    muster::ffi::muster_set_event_callback(None);
}

/// A pane's port that the settings forbid opening is refused whole.
#[test]
fn a_panes_port_is_not_opened_with_open_urls_denied() {
    let _turn = muster::testing::fresh_session();
    let answer = open_a_listening_panes_port("open_urls = \"deny\"\n");
    assert!(
        matches!(answer.payload, Some(response::Payload::Failure(ref f)) if f.reason.contains("open_urls")),
        "{answer:?}"
    );
    assert!(OPENED.lock().unwrap().is_empty(), "a refused open opened nothing");
    muster::ffi::muster_set_event_callback(None);
}

/// What a window answers when asked to open the one port `p1` listens on, with `settings` at the
/// top of its config file.
fn open_a_listening_panes_port(settings: &str) -> Response {
    OPENED.lock().unwrap().clear();
    muster::ffi::muster_set_event_callback(Some(capture));
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.type_into(
        "p1",
        "python3 -c 'import socket,time; s=socket.socket(); s.bind((\"127.0.0.1\", 0)); \
         s.listen(); print(\"LISTENING\"); time.sleep(60)'",
    );
    muster_harness::requests::until_text(&mut control, "p1", "LISTENING\n");
    let config_path = daemon.muster_config();
    let base = std::fs::read_to_string(&config_path).unwrap();
    std::fs::write(&config_path, format!("{settings}{base}")).unwrap();
    start_window_with_config(&config_path, &daemon.root().join("run.jsonl"));
    dispatch_socket(&Request {
        payload: Some(request::Payload::OpenPanePort(OpenPanePort {
            pane_id: "p1".to_string(),
            port: None,
        })),
        from_pane: "p1".to_string(),
        ..Request::default()
    })
}
