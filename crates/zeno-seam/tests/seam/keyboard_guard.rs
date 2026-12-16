//! A request answered late takes the keyboard only if nobody moved it by hand since the press,
//! against a real daemon.
//!
//! The shell sends Split, New Tab and the rest off its main thread, so their daemon's answer can
//! arrive after a click. The core moves the keyboard as that answer lands, so the guard has to
//! be the core's. A late answer is modeled here without timing: the count is read, the keyboard
//! is moved by hand, and the request then carries the count from before the move, which is what
//! it would carry had the move happened while its daemon was slow.

use std::sync::Mutex;

use prost::Message;
use zeno::proto::{
    CenteredFloat, CreateTab, Event, FocusPane, FocusRosterRelative, FocusWaits, HidePane,
    OpenWindow, ReadKeyboardMoves, Request, Response, RosterChanged, SetFloatingPane, SplitPane,
    Startup, ViewChanged, event, request, response, set_floating_pane,
};
use zeno::testing::assert_ok;
use zeno_harness::{Daemon, until};

#[test]
fn a_split_answered_after_a_click_leaves_the_keyboard_where_the_click_put_it() {
    let _turn = zeno::testing::fresh_session();
    let _daemon = a_window();
    let first = keyboard().expect("the window opened with the keyboard on a pane");
    let second = made(answer(split(), None));
    assert_eq!(keyboard().as_deref(), Some(second.as_str()), "an unguarded split took no keyboard");

    let pressed = moves();
    focus(&first);
    let late = made(answer(split(), Some(pressed)));
    assert!(panes().contains(&late), "the late split made no pane");
    assert_eq!(keyboard().as_deref(), Some(first.as_str()), "the late split took the keyboard");

    let current = made(answer(split(), Some(moves())));
    assert_eq!(keyboard().as_deref(), Some(current.as_str()), "an unmoved split did not follow");
}

#[test]
fn a_tab_made_after_a_click_is_made_behind_the_one_on_screen() {
    let _turn = zeno::testing::fresh_session();
    let _daemon = a_window();
    let first = keyboard().expect("the window opened with the keyboard on a pane");
    let shown = on_screen();

    let pressed = moves();
    focus(&first);
    let tab = made(answer(
        request::Payload::CreateTab(CreateTab { take_focus: true, ..CreateTab::default() }),
        Some(pressed),
    ));
    assert!(panes().contains(&tab), "the late tab is not listed");
    assert_eq!(keyboard().as_deref(), Some(first.as_str()), "the late tab took the keyboard");
    assert_eq!(on_screen(), shown, "the late tab came on screen");
}

#[test]
fn a_late_focus_moves_nothing_after_a_click_and_counts_as_no_move_by_hand() {
    let _turn = zeno::testing::fresh_session();
    let _daemon = a_window();
    let first = keyboard().expect("the window opened with the keyboard on a pane");
    let second = made(answer(split(), None));

    let pressed = moves();
    focus(&second);
    assert_eq!(moves(), pressed + 1, "a focus by hand was not counted");

    let late = moves();
    assert_ok(&answer(focus_pane(&first), Some(pressed)));
    assert_eq!(keyboard().as_deref(), Some(second.as_str()), "a stale focus moved the keyboard");
    assert_ok(&answer(focus_pane(&first), Some(late)));
    assert_eq!(keyboard().as_deref(), Some(first.as_str()), "an unmoved focus did not go");
    assert_eq!(moves(), late, "a guarded focus was counted as a move by hand");
}

#[test]
fn a_minimized_float_is_not_restored_by_a_focus_that_may_not_wait() {
    let _turn = zeno::testing::fresh_session();
    let _daemon = a_window();
    let first = keyboard().expect("the window opened with the keyboard on a pane");
    let float = made(answer(split(), None));
    change_float(&float, set_floating_pane::Change::Float(CenteredFloat {}));
    change_float(&float, set_floating_pane::Change::Minimized(true));
    assert_eq!(keyboard().as_deref(), Some(first.as_str()));

    assert_eq!(waits(&float), Some(float.clone()), "a minimized float was not said to wait");
    assert_eq!(
        keyboard().as_deref(),
        Some(first.as_str()),
        "a focus that waits moved the keyboard"
    );
    assert_eq!(minimized(&float), Some(true), "a focus that may not wait restored the float");

    assert_eq!(waits(&first), None, "a shown pane was said to wait");
    assert_ok(&answer(focus_pane(&float), Some(moves())));
    assert_eq!(keyboard().as_deref(), Some(float.as_str()), "the focus sent to wait did not go");
    assert_eq!(minimized(&float), Some(false));
}

#[test]
fn a_focus_that_waits_answers_its_own_count_which_a_later_click_outdates() {
    let _turn = zeno::testing::fresh_session();
    let _daemon = a_window();
    let first = keyboard().expect("the window opened with the keyboard on a pane");
    let float = made(answer(split(), None));
    change_float(&float, set_floating_pane::Change::Float(CenteredFloat {}));
    change_float(&float, set_floating_pane::Change::Minimized(true));

    let waits = waiting(&float).expect("a minimized float was not said to wait");
    assert_eq!(waits.keyboard_unless_moved_since, moves(), "the count was not the focus's own");
    focus(&first);
    assert_ok(&answer(focus_pane(&float), Some(waits.keyboard_unless_moved_since)));
    assert_eq!(keyboard().as_deref(), Some(first.as_str()), "the retry took back a later click");
    assert_eq!(minimized(&float), Some(false), "the retry did not restore the float");
}

#[test]
fn a_roster_step_that_waited_its_turn_goes_nowhere_after_a_click() {
    let _turn = zeno::testing::fresh_session();
    let _daemon = a_window();
    let first = keyboard().expect("the window opened with the keyboard on a pane");
    let second = made(answer(split(), None));
    let pressed = moves();
    focus(&first);
    let step = || {
        request::Payload::FocusRosterRelative(FocusRosterRelative {
            direction: "next".to_string(),
            ..FocusRosterRelative::default()
        })
    };

    assert_ok(&answer(step(), Some(pressed)));
    assert_eq!(keyboard().as_deref(), Some(first.as_str()), "a stale step moved the keyboard");
    assert_eq!(moves(), pressed + 1, "a step waiting its turn was counted as a move by hand");

    assert_ok(&answer(step(), Some(moves())));
    assert_eq!(keyboard().as_deref(), Some(second.as_str()), "a current step did not go");
}

#[test]
fn a_float_under_another_is_not_raised_by_a_focus_that_may_not_wait() {
    let _turn = zeno::testing::fresh_session();
    let _daemon = a_window();
    let first = keyboard().expect("the window opened with the keyboard on a pane");
    let back = made(answer(split(), None));
    change_float(&back, set_floating_pane::Change::Float(CenteredFloat {}));
    let beside_first = request::Payload::SplitPane(SplitPane {
        pane_id: first,
        side: "right".to_string(),
        take_focus: true,
        ..SplitPane::default()
    });
    let front = made(answer(beside_first, None));
    change_float(&front, set_floating_pane::Change::Float(CenteredFloat {}));
    assert_eq!(keyboard().as_deref(), Some(front.as_str()));

    assert_eq!(waits(&back), Some(back.clone()), "a float under another was not said to wait");
    assert_eq!(keyboard().as_deref(), Some(front.as_str()));
    assert_eq!(waits(&front), None, "the front float was said to wait");
}

#[test]
fn a_hidden_pane_is_not_brought_back_by_a_focus_that_may_not_wait() {
    let _turn = zeno::testing::fresh_session();
    let _daemon = a_window();
    let first = keyboard().expect("the window opened with the keyboard on a pane");
    let hidden = made(answer(split(), None));
    assert_ok(&answer(
        request::Payload::HidePane(HidePane { pane_id: hidden.clone(), ..HidePane::default() }),
        None,
    ));
    until(
        "the pane to be hidden",
        || is_hidden(&hidden),
        || format!("the last roster: {:?}", latest_roster()),
    );

    assert_eq!(waits(&hidden), Some(hidden.clone()), "a hidden pane was not said to wait");
    assert!(is_hidden(&hidden), "a focus that may not wait brought the pane back");
    assert_eq!(keyboard().as_deref(), Some(first.as_str()));
}

/// The pane a focus sent `without_waiting` says it would wait on, or `None` when it went.
fn waits(pane: &str) -> Option<String> {
    waiting(pane).map(|waits| waits.pane_id)
}

fn waiting(pane: &str) -> Option<FocusWaits> {
    let asked = request::Payload::FocusPane(FocusPane {
        pane_id: pane.to_string(),
        without_waiting: true,
        ..FocusPane::default()
    });
    match answer(asked, None).payload {
        Some(response::Payload::FocusWaits(waits)) => Some(waits),
        Some(response::Payload::Ok(_)) => None,
        other => panic!("a focus that may not wait answered {other:?}"),
    }
}

fn change_float(pane: &str, change: set_floating_pane::Change) {
    assert_ok(&answer(
        request::Payload::SetFloatingPane(SetFloatingPane {
            pane_id: pane.to_string(),
            change: Some(change),
            ..SetFloatingPane::default()
        }),
        None,
    ));
}

fn minimized(pane: &str) -> Option<bool> {
    latest_view()?.floating.iter().find_map(|float| {
        let leaf = float.leaf.as_ref()?;
        crate::view::leaves(leaf)
            .iter()
            .any(|(_, id)| id == pane)
            .then(|| float.placement.as_ref().is_some_and(|placement| placement.minimized))
    })
}

fn is_hidden(pane: &str) -> bool {
    latest_roster().is_some_and(|roster| {
        roster.hidden.iter().any(|tab| tab.panes.iter().any(|held| held.pane_id == pane))
    })
}

fn split() -> request::Payload {
    request::Payload::SplitPane(SplitPane {
        side: "right".to_string(),
        take_focus: true,
        ..SplitPane::default()
    })
}

fn focus_pane(pane: &str) -> request::Payload {
    request::Payload::FocusPane(FocusPane { pane_id: pane.to_string(), ..FocusPane::default() })
}

/// A click on a pane: a move by hand.
fn focus(pane: &str) {
    assert_ok(&answer(focus_pane(pane), None));
    assert_eq!(keyboard().as_deref(), Some(pane), "a click did not move the keyboard");
}

fn moves() -> u64 {
    match answer(request::Payload::ReadKeyboardMoves(ReadKeyboardMoves {}), None).payload {
        Some(response::Payload::KeyboardMoves(moves)) => moves.by_hand,
        other => panic!("the core answered a ReadKeyboardMoves with {other:?}"),
    }
}

fn made(response: Response) -> String {
    match response.payload {
        Some(response::Payload::Made(made)) => made.pane_id,
        other => panic!("a request that makes a pane answered {other:?}"),
    }
}

/// A daemon, and a window open onto its one pane with the keyboard on it.
fn a_window() -> Daemon {
    let daemon = Daemon::start_built();
    *ROSTER.lock().expect("a panicking test poisoned the roster") = None;
    *VIEW.lock().expect("a panicking test poisoned the view") = None;
    zeno::ffi::zeno_set_event_callback(Some(note));
    assert_ok(&answer(
        request::Payload::Startup(Startup {
            config_path: daemon.zeno_config().to_string_lossy().into_owned(),
            ..Startup::default()
        }),
        None,
    ));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default()), None));
    until(
        "the window to open onto a pane with the keyboard on it",
        || keyboard().is_some(),
        || format!("the last view the core published: {:?}", latest_view()),
    );
    daemon
}

fn panes() -> Vec<String> {
    latest_roster()
        .map(|roster| {
            roster
                .tabs
                .iter()
                .flat_map(|tab| tab.panes.iter().map(|pane| pane.pane_id.clone()))
                .collect()
        })
        .unwrap_or_default()
}

fn on_screen() -> Option<String> {
    latest_roster()?.tabs.into_iter().find(|tab| tab.on_screen).map(|tab| tab.tab_id)
}

fn keyboard() -> Option<String> {
    crate::view::keyboard_pane(&latest_view()?)
}

static ROSTER: Mutex<Option<RosterChanged>> = Mutex::new(None);
static VIEW: Mutex<Option<ViewChanged>> = Mutex::new(None);

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which
    // is the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    match event.payload {
        Some(event::Payload::RosterChanged(roster)) => {
            *ROSTER.lock().expect("a panicking test poisoned the roster") = Some(roster);
        }
        Some(event::Payload::ViewChanged(view)) => {
            *VIEW.lock().expect("a panicking test poisoned the view") = Some(view);
        }
        _ => {}
    }
}

fn latest_roster() -> Option<RosterChanged> {
    ROSTER.lock().expect("a panicking test poisoned the roster").clone()
}

fn latest_view() -> Option<ViewChanged> {
    VIEW.lock().expect("a panicking test poisoned the view").clone()
}

fn answer(payload: request::Payload, since: Option<u64>) -> Response {
    let mut request = Request::new(payload);
    request.keyboard_unless_moved_since = since;
    let reply = zeno::dispatch(&request.encode_to_vec());
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}
