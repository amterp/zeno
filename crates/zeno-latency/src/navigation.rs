//! How long a tab switch and a pane focus take in the core, and whether either waits for the
//! workstation's daemon.
//!
//! The core runs in this process against a daemon of its own, as it does inside the app, and
//! each switch is one request dispatched and timed on this thread. It is measured twice: with
//! the daemon answering, and with every request that would change the daemon's workspace held
//! before it reaches the daemon. A switch that waited for the daemon would not return in the
//! second round at all.

use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

use prost::Message;
use zeno::proto::{
    CreateTab, Event, FocusPane, FocusTab, OpenWindow, ReadWindow, Request, Response, SplitPane,
    Startup, event, request, response,
};
use zeno_daemon_proto::{self as daemon_proto, session_request, workspace_request};
use zeno_harness::{Daemon, until};

use crate::stats::{Row, Verdict};

const WINDOW: &str = "window-1";

/// How far apart the two rounds' medians may be and still count as the same: what a
/// dispatch's own timings vary by on a quiet machine.
const NOISE_MS: f64 = 0.25;

/// Both rounds' timings, and what they say about the rule that navigation waits for no daemon.
pub(crate) fn run(daemon: &Path, samples: usize) -> (Vec<Row>, Vec<Verdict>) {
    let answering = round(daemon, samples, false);
    let held = round(daemon, samples, true);
    let rows = vec![
        crate::row("tab switch, daemon answering", &answering.tab),
        crate::row("tab switch, workspace requests held", &held.tab),
        crate::row("pane focus, daemon answering", &answering.pane),
        crate::row("pane focus, workspace requests held", &held.pane),
    ];
    let mut verdicts = vec![Verdict {
        target: "a tab switch and a pane focus return while the daemon holds every workspace \
                 request"
            .to_string(),
        measured: format!(
            "{} of {} switches showed their tab on return, with {} requests held",
            held.shown,
            held.tab.len(),
            held.requests_held
        ),
        met: held.shown == held.tab.len() && held.requests_held > 0,
    }];
    for (what, with, without) in
        [("tab switch", &rows[1], &rows[0]), ("pane focus", &rows[3], &rows[2])]
    {
        let allowed = without.p95.max(without.median + NOISE_MS);
        verdicts.push(Verdict {
            target: format!("{what} with requests held no slower than with the daemon answering"),
            measured: format!(
                "median {:.2} ms held, {:.2} ms answering (allowed {allowed:.2})",
                with.median, without.median
            ),
            met: with.median <= allowed,
        });
    }
    (rows, verdicts)
}

struct Round {
    tab: Vec<f64>,
    pane: Vec<f64>,
    /// How many tab switches had their tab in the view by the time the dispatch returned.
    shown: usize,
    requests_held: usize,
}

/// One window with two tabs, the second split in two, and `samples` switches of each kind.
fn round(binary: &Path, samples: usize, hold: bool) -> Round {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start(binary);
    let relayed = hold.then(|| daemon.holding_requests_where(changes_the_workspace));
    let config = match &relayed {
        Some((relay, _)) => relay.zeno_config(),
        None => daemon.zeno_config(),
    };

    forget_events();
    zeno::ffi::zeno_set_event_callback(Some(note));
    ask(&Request::new(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        state_path: daemon.root().join("windows/window-1.toml").to_string_lossy().into_owned(),
        tab_holders_path: daemon.root().join("holding/tabs.toml").to_string_lossy().into_owned(),
        ..Startup::default()
    })));
    ask(&Request::new(request::Payload::OpenWindow(OpenWindow::default())));
    until("the window to open onto a tab", || showing().is_some(), String::new);
    let first = showing().expect("just waited for it");
    ask(&in_window(request::Payload::CreateTab(CreateTab {
        take_focus: true,
        ..CreateTab::default()
    })));
    until(
        "the window to show a second tab",
        || showing().is_some_and(|tab| tab != first),
        String::new,
    );
    let second = showing().expect("just waited for it");
    let before = panes();
    let pane = before.last().cloned().expect("the second tab has a pane");
    ask(&in_window(request::Payload::SplitPane(SplitPane {
        pane_id: pane.clone(),
        side: "right".to_string(),
        ..SplitPane::default()
    })));
    until("the second tab to hold two panes", || panes().len() > before.len(), String::new);
    let other = panes().into_iter().find(|held| !before.contains(held)).expect("just waited");

    let mut round = Round { tab: Vec::new(), pane: Vec::new(), shown: 0, requests_held: 0 };
    for sample in 0..samples {
        let target = if sample % 2 == 0 { &first } else { &second };
        round.tab.push(timed(&in_window(request::Payload::FocusTab(FocusTab {
            tab_id: target.clone(),
            ..FocusTab::default()
        }))));
        round.shown += usize::from(showing().as_ref() == Some(target));
    }
    // Both panes are in the second tab, so each focus moves the keyboard and no tab.
    ask(&in_window(request::Payload::FocusTab(FocusTab { tab_id: second, ..FocusTab::default() })));
    for sample in 0..samples {
        let target = if sample % 2 == 0 { &pane } else { &other };
        round.pane.push(timed(&in_window(request::Payload::FocusPane(FocusPane {
            pane_id: target.clone(),
            ..FocusPane::default()
        }))));
    }
    if let Some((_, gate)) = &relayed {
        round.requests_held = gate.held();
        gate.release_all();
    }
    zeno::ffi::zeno_set_event_callback(None);
    round
}

pub(crate) fn in_window(payload: request::Payload) -> Request {
    Request::new(payload).for_window(WINDOW)
}

pub(crate) fn dispatch(request: &Request) -> Response {
    let reply = zeno::dispatch(&request.encode_to_vec());
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}

pub(crate) fn ask(request: &Request) -> Response {
    let response = dispatch(request);
    zeno::testing::assert_ok(&response);
    response
}

/// One request's time in the core, in milliseconds.
fn timed(request: &Request) -> f64 {
    let bytes = request.encode_to_vec();
    let began = Instant::now();
    let reply = zeno::dispatch(&bytes);
    let took = began.elapsed().as_secs_f64() * 1000.0;
    let response = Response::decode(reply.as_slice()).expect("a response this build knows");
    zeno::testing::assert_ok(&response);
    took
}

fn panes() -> Vec<String> {
    match dispatch(&in_window(request::Payload::ReadWindow(ReadWindow::default()))).payload {
        Some(response::Payload::Window(window)) => {
            window.panes.into_iter().map(|held| held.pane_id).collect()
        }
        _ => Vec::new(),
    }
}

static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which
    // is the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    if let Ok(event) = Event::decode(bytes)
        && matches!(event.payload, Some(event::Payload::ViewChanged(_)))
    {
        EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(event);
    }
}

fn forget_events() {
    EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
}

/// The tab the window was last told it shows.
fn showing() -> Option<String> {
    let mut events = EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // Only the newest view is ever read, and a round sends thousands.
    let last = events.pop()?;
    events.clear();
    events.push(last.clone());
    match last.payload {
        Some(event::Payload::ViewChanged(view)) if view.tree.is_some() => Some(view.tab_id),
        _ => None,
    }
}

/// A request that changes the daemon's workspace, which is every workspace request but a read.
fn changes_the_workspace(request: &daemon_proto::Request) -> bool {
    matches!(
        &request.service,
        Some(daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
            request: Some(session_request::Request::Workspace(asked)),
        })) if !matches!(asked.ask, Some(workspace_request::Ask::Get(_)))
    )
}
