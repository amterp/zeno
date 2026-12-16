//! The person at the desk, as a window tells the daemon on its machine (MIP-10, section 4; Fencil:
//! public-api-subscription-events-and-budgets):
//! whether Zeno is in front, when somebody last used it, and what it showed them.

use std::cell::RefCell;
use std::time::{SystemTime, UNIX_EPOCH};

use prost::Message;
use zeno::proto::{
    AttentionShown, AttentionShownAs, KeyDown, KeyEvent, OpenWindow, Request, Response, Startup,
    WindowFocus, request,
};
use zeno::testing::assert_ok;
use zeno_daemon_proto as daemon_proto;
use zeno_harness::requests::{create, in_new_tab, make, snapshot, subscribe_request, until_text};
use zeno_harness::{Control, Daemon, until};

/// A window reports to its daemon as soon as it attends, again when it gains the OS's focus, and
/// at once when somebody first types; and passes on what it showed them.
#[test]
fn a_window_tells_its_daemon_of_the_person_at_the_desk() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");
    open_window(&daemon);

    let mut client = daemon.connect();
    let reported = until_presence(&mut client, "the window to report", |presence| presence.known);
    assert!(reported.attended, "{reported:?}");
    assert!(!reported.in_front, "no window has the OS's focus yet: {reported:?}");

    assert_ok(&answer(request::Payload::WindowFocus(WindowFocus {
        focused: true,
        ..Default::default()
    })));
    let focused = until_presence(&mut client, "Zeno to be in front", |presence| presence.in_front);
    assert_eq!(focused.last_input_at_ms, None, "{focused:?}");

    let before_ms = SystemTime::now().duration_since(UNIX_EPOCH).expect("after 1970").as_millis();
    press("KeyA", "a");
    let keystroke = format!("a keystroke at or after {before_ms} ms since the Unix epoch");
    until_presence(&mut client, &keystroke, |presence| {
        presence.last_input_at_ms.is_some_and(|at_ms| u128::from(at_ms) >= before_ms)
    });

    let subscribed = control.ask(subscribe_request());
    assert_eq!(subscribed.outcome(), daemon_proto::Outcome::Done);
    assert_ok(&answer(request::Payload::AttentionShown(AttentionShown {
        daemon_id: "local".to_string(),
        pane_id: "p1".to_string(),
        shown_as: AttentionShownAs::Notification.into(),
        why: "blocked".to_string(),
        ..AttentionShown::default()
    })));
    let shown = loop {
        if let Some(daemon_proto::event::Event::Shown(shown)) = control.next_event().event {
            break shown;
        }
    };
    assert_eq!(shown.about, Some(daemon_proto::shown::About::Pane("p1".to_string())));
    assert_eq!(
        (shown.shown_as(), shown.why.as_str()),
        (daemon_proto::ShownAs::Notification, "blocked")
    );
}

/// The session that starts in place of another knows nothing of the person in the one before it.
#[test]
fn a_fresh_session_reports_nothing_of_the_person_in_the_last_one() {
    let turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let mut client = daemon.connect();
    make(&mut client, create("p1", in_new_tab("t1")));
    until_text(&mut client, "p1", "$");
    open_window(&daemon);
    assert_ok(&answer(request::Payload::WindowFocus(WindowFocus {
        focused: true,
        ..Default::default()
    })));
    press("KeyA", "a");
    until_presence(&mut client, "the first session to report its person", |presence| {
        presence.in_front && presence.last_input_at_ms.is_some()
    });

    turn.relaunch();
    until_presence(&mut client, "the first session's report to end", |presence| !presence.known);
    open_window(&daemon);
    let reported =
        until_presence(&mut client, "the second session to report", |presence| presence.known);
    assert_eq!(reported.last_input_at_ms, None, "{reported:?}");
    assert!(!reported.in_front, "{reported:?}");
}

fn open_window(daemon: &Daemon) {
    for payload in [
        request::Payload::Startup(Startup {
            config_path: daemon.zeno_config().to_string_lossy().into_owned(),
            ..Startup::default()
        }),
        request::Payload::OpenWindow(OpenWindow::default()),
    ] {
        assert_ok(&answer(payload));
    }
}

fn until_presence(
    client: &mut Control,
    what: &str,
    ready: impl Fn(&daemon_proto::Presence) -> bool,
) -> daemon_proto::Presence {
    let last = RefCell::new(daemon_proto::Presence::default());
    until(
        what,
        || {
            *last.borrow_mut() = snapshot(client).presence.unwrap_or_default();
            ready(&last.borrow())
        },
        || format!("the daemon has {:?}", last.borrow()),
    );
    last.into_inner()
}

fn press(key: &str, text: &str) {
    let down = KeyDown {
        key: Some(KeyEvent {
            action: "press".to_string(),
            key: key.to_string(),
            text: text.to_string(),
            ..KeyEvent::default()
        }),
        ..KeyDown::default()
    };
    assert_ok(&answer(request::Payload::KeyDown(down)));
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    Response::decode(zeno::dispatch(&bytes).as_slice()).expect("a response this build knows")
}
