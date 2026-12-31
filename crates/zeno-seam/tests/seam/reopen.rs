//! A window coming back the way it was left, against a real daemon.
//!
//! The arrangement is the one thing Zeno owns and no daemon can answer: which of its tabs
//! this window was showing, in what order, at what widths. `composition-saved.json` pins the
//! rules for reading a saved arrangement back; what needs a daemon is the round trip - that a
//! window settles, writes, and that a second one opening onto the same session shows the same
//! thing.
//!
//! Two processes cannot be had here, because the seam holds one session per process. So the
//! file is the seam: this drives a window, reads what it wrote, and asserts on that - which is
//! also the only part a second process would have to go on. `Turn::relaunch` then takes the
//! other half of the round trip, opening a second window onto the file the first one left, in
//! the same test.
//!
//! The window somebody asks for is here too, because it is the same subject from the other
//! side: what a launch does about the arrangement the one before it left. A window Zeno comes
//! back to takes it; a window somebody asked for takes none of it.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use prost::Message;
use zeno::proto::{
    CreateTab, Event, OpenWindow, ReadClosedPanes, ReadWindow, ReopenPane, Request, Response,
    SplitPane, Startup, ViewChanged, event, request, response,
};
use zeno::testing::assert_ok;
use zeno_core::mirror::backend::TabId;
use zeno_daemon_proto::Outcome;
use zeno_harness::requests::{
    among_helpers, close_request, close_with_idle_helpers, create, expect, helper, in_new_tab,
    make, snapshot,
};
use zeno_harness::{Daemon, until};

#[test]
fn default_reopen_prefers_a_parent_and_falls_back_to_an_only_helper() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    make(&mut control, create("keeper", in_new_tab("t0")));
    make(&mut control, create("parent", in_new_tab("t1")));
    for (pane, tab) in [("helper-a", "t2"), ("helper-b", "t3")] {
        make(&mut control, helper(pane, "parent", among_helpers(tab, "helpers")));
    }
    super::surface_input::open_on(&daemon, "");
    let request_reopen = |pane: &str| {
        answer(request::Payload::ReopenPane(ReopenPane { pane: pane.into(), take_focus: false }))
    };
    let reopened = |pane: &str| match request_reopen(pane).payload {
        Some(response::Payload::Reopened(reopened)) => reopened.pane_id,
        other => panic!("reopen {pane:?} answered {other:?}"),
    };
    let closed = || match answer(request::Payload::ReadClosedPanes(ReadClosedPanes {})).payload {
        Some(response::Payload::ClosedPanes(list)) => list.panes,
        other => panic!("closed pane list answered {other:?}"),
    };

    close_with_idle_helpers(&daemon, "parent", true);
    until(
        "the window to list all three closes",
        || closed().len() == 3,
        || format!("{:?}", closed()),
    );
    let list = closed();
    assert!(list[0].pane_id.starts_with("helper-"), "{list:?}");
    assert_eq!(list[2].pane_id, "parent", "{list:?}");
    let parent = list[2].callsign.clone();
    let named: Vec<(bool, &str)> =
        list.iter().map(|pane| (pane.closed_with_parent, pane.parent_callsign.as_str())).collect();
    assert_eq!(named, [(true, parent.as_str()), (true, parent.as_str()), (false, "")], "{list:?}");
    assert_eq!(reopened(&list[0].callsign), list[0].pane_id);
    until("the explicit reopen to leave two closed panes", || closed().len() == 2, ());
    assert!(closed()[0].pane_id.starts_with("helper-"));
    assert_eq!(reopened(""), "parent");
    until("the parent to bring back its remaining closed helper", || closed().is_empty(), ());

    close_with_idle_helpers(&daemon, "parent", false);
    until(
        "only the helpers to be remembered as closed",
        || closed().len() == 2,
        || format!("{:?}", closed()),
    );
    let list = closed();
    assert!(list.iter().all(|pane| pane.pane_id.starts_with("helper-")), "{list:?}");
    assert_eq!(reopened(&list[0].callsign), list[0].pane_id);
    until("one helper alone to be available for reopen", || closed().len() == 1, ());
    assert_eq!(reopened(""), list[1].pane_id);
    until("the window to have no closed panes left", || closed().is_empty(), ());
    assert!(matches!(request_reopen("").payload, Some(response::Payload::Failure(failure))
        if failure.reason.contains("no pane closed")));
}

/// A helper's parent can be on another machine, and the window names it all the same: the helper's
/// own daemon remembers the parent only by its id.
#[test]
fn a_helper_closed_with_a_parent_on_another_machine_names_it() {
    let _turn = zeno::testing::fresh_session();
    let laptop = Daemon::start_held();
    let devenv = Daemon::start_held();
    make(&mut devenv.connect(), create("p1devenv00", in_new_tab("t1devenv00")));
    make(&mut laptop.connect(), create("keeper", in_new_tab("t0")));
    make(&mut laptop.connect(), helper("helper", "p1devenv00", among_helpers("t2", "helpers")));
    let parent = snapshot(&mut devenv.connect())
        .panes
        .into_iter()
        .find(|pane| pane.pane == "p1devenv00")
        .and_then(|pane| pane.callsign)
        .expect("the parent has a callsign");
    super::surface_input::open_at(&laptop.zeno_config_naming("laptop", &[("devenv", &devenv)]));
    let closed = || match answer(request::Payload::ReadClosedPanes(ReadClosedPanes {})).payload {
        Some(response::Payload::ClosedPanes(list)) => list.panes,
        other => panic!("closed pane list answered {other:?}"),
    };

    expect(&mut devenv.connect(), close_request("p1devenv00"), Outcome::Done);
    until(
        "the window to tell the laptop that the helper's parent closed",
        || {
            snapshot(&mut laptop.connect())
                .panes
                .iter()
                .any(|pane| pane.pane == "helper" && pane.parent_closed)
        },
        || format!("{:?}", snapshot(&mut laptop.connect()).panes),
    );
    let shown = match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => window.parent_callsigns,
        other => panic!("the window answered {other:?}"),
    };
    assert_eq!(shown.get("p1devenv00"), Some(&parent), "{shown:?}");
    laptop.advance(Duration::from_secs(30));
    until(
        "the helper to come to rest",
        || snapshot(&mut laptop.connect()).panes.iter().all(|pane| pane.rest.is_some()),
        (),
    );
    laptop.advance(Duration::from_secs(20));
    until(
        "the helper to close with its parent",
        || closed().iter().any(|pane| pane.pane_id == "helper"),
        || format!("{:?}", closed()),
    );
    let helper = closed().into_iter().find(|pane| pane.pane_id == "helper").expect("listed");
    assert!(helper.closed_with_parent, "{helper:?}");
    assert_eq!(helper.parent_callsign, parent, "{helper:?}");
}

#[test]
fn reopening_a_closed_tabs_only_pane_puts_the_tab_back_in_place() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    make(&mut control, create("p-first", in_new_tab("t-first")));
    make(&mut control, create("p-middle", in_new_tab("t-middle")));
    make(&mut control, create("p-last", in_new_tab("t-last")));
    super::surface_input::open_on(&daemon, "");

    let tab_panes = || match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => window
            .roster
            .unwrap_or_default()
            .tabs
            .into_iter()
            .map(|tab| tab.panes.into_iter().map(|pane| pane.pane_id).collect::<Vec<_>>())
            .collect::<Vec<_>>(),
        other => panic!("read window answered {other:?}"),
    };
    let closed = || match answer(request::Payload::ReadClosedPanes(ReadClosedPanes {})).payload {
        Some(response::Payload::ClosedPanes(list)) => list.panes,
        other => panic!("closed pane list answered {other:?}"),
    };

    until(
        "all three tabs in the window",
        || tab_panes() == vec![vec!["p-first"], vec!["p-middle"], vec!["p-last"]],
        || format!("{:?}", tab_panes()),
    );

    // Close the middle tab's sole pane and reopen it: it returns between first and last.
    expect(&mut control, close_request("p-middle"), Outcome::Done);
    until(
        "the middle tab to close and be remembered",
        || tab_panes() == vec![vec!["p-first"], vec!["p-last"]] && closed().len() == 1,
        || format!("tabs={:?} closed={:?}", tab_panes(), closed()),
    );
    let reopened =
        answer(request::Payload::ReopenPane(ReopenPane { pane: String::new(), take_focus: true }));
    assert!(matches!(reopened.payload, Some(response::Payload::Reopened(_))), "{reopened:?}");
    until(
        "the reopened middle tab to return to the middle",
        || tab_panes() == vec![vec!["p-first"], vec!["p-middle"], vec!["p-last"]],
        || format!("{:?}", tab_panes()),
    );

    // Close the first tab's sole pane and reopen it: it returns to the front.
    expect(&mut control, close_request("p-first"), Outcome::Done);
    until(
        "the first tab to close",
        || tab_panes() == vec![vec!["p-middle"], vec!["p-last"]] && closed().len() == 1,
        || format!("tabs={:?} closed={:?}", tab_panes(), closed()),
    );
    let reopened =
        answer(request::Payload::ReopenPane(ReopenPane { pane: String::new(), take_focus: false }));
    assert!(matches!(reopened.payload, Some(response::Payload::Reopened(_))), "{reopened:?}");
    until(
        "the reopened first tab to return to the front",
        || tab_panes() == vec![vec!["p-first"], vec!["p-middle"], vec!["p-last"]],
        || format!("{:?}", tab_panes()),
    );
}

type Stops = fn(&event::Payload) -> bool;

/// Which event a daemon's notices stop at, if any. A follower changes what the window knows as an
/// event arrives, and the window acts on it on the notice thread, so a thread stopped here leaves
/// the window behind what it knows.
static STOPS_AT: Mutex<Option<Stops>> = Mutex::new(None);
static STOPPED: AtomicBool = AtomicBool::new(false);

fn stops_at(payload: &event::Payload) -> bool {
    STOPS_AT.lock().expect("nothing panics holding this").is_some_and(|stops| stops(payload))
}

extern "C" fn stop_notices(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which
    // is the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    let Some(payload) = event.payload else { return };
    let on_notices =
        std::thread::current().name().is_some_and(|name| name.starts_with("zeno-notice-"));
    if !on_notices || !stops_at(&payload) {
        return;
    }
    STOPPED.store(true, Ordering::Relaxed);
    let until = Instant::now() + zeno_harness::PATIENCE;
    while stops_at(&payload) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Lets the notices go on when dropped, so that a failed test does not leave them stopped.
struct Notices;

impl Notices {
    fn stop_at(stops: Stops) -> Notices {
        STOPPED.store(false, Ordering::Relaxed);
        *STOPS_AT.lock().expect("nothing panics holding this") = Some(stops);
        Notices
    }

    fn wait_until_stopped() {
        until("the notices to stop", || STOPPED.load(Ordering::Relaxed), String::new);
    }
}

impl Drop for Notices {
    fn drop(&mut self) {
        *STOPS_AT.lock().expect("nothing panics holding this") = None;
    }
}

fn panes_by_tab() -> Vec<Vec<String>> {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => window
            .roster
            .unwrap_or_default()
            .tabs
            .into_iter()
            .map(|tab| tab.panes.into_iter().map(|pane| pane.pane_id).collect())
            .collect(),
        other => panic!("read window answered {other:?}"),
    }
}

fn is_closed(pane: &str) -> bool {
    match answer(request::Payload::ReadClosedPanes(ReadClosedPanes {})).payload {
        Some(response::Payload::ClosedPanes(list)) => {
            list.panes.iter().any(|closed| closed.pane_id == pane)
        }
        other => panic!("closed pane list answered {other:?}"),
    }
}

/// How far the window has got with a close when its pane is reopened.
#[derive(Clone, Copy, PartialEq)]
enum Behind {
    /// It knows of the close, and has not taken the tab out.
    Untouched,
    /// It has taken the tab out, and has not come to the pane.
    Removed,
    /// Something else had it take the tab out before it came to the tab's own notice.
    RemovedByAnother,
}

/// Closes `first` of four tabs, has the window reopen `asked` while it is `behind`, and checks
/// that `first` comes back in front.
fn first_tab_reopens_in_front(behind: Behind, asked: &str) {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    for name in ["old", "first", "middle", "last"] {
        make(&mut control, create(name, in_new_tab(&format!("t-{name}"))));
    }
    super::surface_input::open_on(&daemon, "");
    until("the window's tabs", || panes_by_tab().len() == 4, || format!("{:?}", panes_by_tab()));
    expect(&mut control, close_request("old"), Outcome::Done);
    until("the old tab to close", || panes_by_tab().len() == 3 && is_closed("old"), String::new);

    // The window comes to what is done after a close only once it has done with the close.
    zeno::ffi::zeno_set_event_callback(Some(stop_notices));
    let copied = Notices::stop_at(|event| matches!(event, event::Payload::ClipboardWrite(_)));
    daemon.type_into("last", r"printf '\033]52;c;Y29waWVk\007'");
    Notices::wait_until_stopped();
    let notices = if behind == Behind::Removed {
        drop(copied);
        Notices::stop_at(
            |event| matches!(event, event::Payload::RosterChanged(roster) if roster.tabs.len() == 2),
        )
    } else {
        copied
    };
    expect(&mut control, close_request("first"), Outcome::Done);
    until("the close to be known", || is_closed("first"), String::new);
    Notices::wait_until_stopped();
    if behind == Behind::RemovedByAnother {
        // A window takes in all its machine holds before it answers a split.
        let split = SplitPane { pane_id: "last".into(), side: "down".into(), ..Default::default() };
        assert_ok(&answer(request::Payload::SplitPane(split)));
    }

    std::thread::scope(|scope| {
        // Answered only once the window can publish, which notices stopped at a roster prevent.
        let reopening = scope.spawn(|| {
            answer(request::Payload::ReopenPane(ReopenPane {
                pane: asked.into(),
                take_focus: false,
            }))
        });
        until("a pane to be reopened", || !is_closed("first") || !is_closed("old"), String::new);
        drop(notices);
        match reopening.join().expect("the reopen answers").payload {
            Some(response::Payload::Reopened(reopened)) => assert_eq!(reopened.pane_id, "first"),
            other => panic!("the reopen answered {other:?}"),
        }
    });
    until(
        "the reopened tab to come back in front",
        || panes_by_tab().first().is_some_and(|tab| tab == &["first"]),
        || format!("{:?}", panes_by_tab()),
    );
}

#[test]
fn a_tab_reopened_before_the_window_takes_it_out_goes_back_in_its_place() {
    first_tab_reopens_in_front(Behind::Untouched, "first");
}

#[test]
fn a_tab_reopened_before_the_window_comes_to_its_pane_goes_back_in_its_place() {
    first_tab_reopens_in_front(Behind::Removed, "first");
}

#[test]
fn a_tab_another_change_took_out_goes_back_in_its_place() {
    first_tab_reopens_in_front(Behind::RemovedByAnother, "first");
}

#[test]
fn a_reopen_naming_no_pane_takes_one_the_window_has_yet_to_come_to() {
    first_tab_reopens_in_front(Behind::Removed, "");
}

#[test]
fn a_window_writes_down_what_it_is_showing() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let state = daemon.zeno_config().with_file_name("window.toml");

    // The statics below outlive a test, so what the last one published is still there and
    // would answer this one's first wait instantly.
    forget_the_view();
    zeno::ffi::zeno_set_event_callback(Some(note));
    open_a_window(&daemon, &state);

    until(
        "the window to open onto a tab",
        || tab_shown().is_some(),
        || format!("the last view the core published: {:?}", latest_view()),
    );
    let first = tab_shown().expect("just waited for it");

    // Somewhere to move to, so what is written down is a choice rather than the only thing
    // there was. A new tab is what a person reaches for several times an hour.
    assert_ok(&answer(request::Payload::CreateTab(CreateTab {
        take_focus: true,
        ..CreateTab::default()
    })));
    until(
        "the window to move onto the tab it asked for",
        || tab_shown().is_some_and(|tab| tab != first),
        || format!("the region still shows {first}"),
    );
    let second = tab_shown().expect("just waited for it");

    zeno::testing::flush_arrangements();
    let written = std::fs::read_to_string(&state)
        .unwrap_or_else(|e| panic!("the window wrote no arrangement to {}: {e}", state.display()));

    // Both tabs, because the window holds both - and `showing` naming the one it ended on. A
    // file that said the first was on screen would be one written at open and never again,
    // which is the failure that looks most like working.
    assert!(
        written.contains(&format!("showing = \"{second}\"")),
        "the arrangement does not say the window was showing {second}:\n{written}"
    );
    assert!(
        written.contains(&first),
        "the arrangement dropped the tab the window moved off ({first}), which it still holds \
         and can switch back to:\n{written}"
    );
    // Intent, not observation. The tab somebody chose is written; how that tab was arranged
    // is not, because it is the daemon's to say and it will have moved on. A file carrying a
    // pane tree is one that can disagree with the session it reopens onto.
    for daemon_truth in ["columns", "rows", "ratio", "split"] {
        assert!(
            !written.contains(daemon_truth),
            "the arrangement wrote down {daemon_truth:?}, which is the daemon's answer and \
             not this window's:\n{written}"
        );
    }
    // Equal widths are a default nobody minds losing on restart; a width somebody dragged is
    // not, which is what turned this from tidiness into something users notice.
    assert!(written.contains("weight"), "no width was written down at all:\n{written}");

    // And the whole point of writing it: a window opening onto this session again shows the
    // tab it was left on. Read through the same rules the core uses, against the tabs this
    // daemon actually holds - which is the check that makes a saved region a wish.
    let saved = zeno_core::composition::saved::from_toml(&written)
        .expect("the core can read back what it just wrote");
    let restorable = saved.restorable(|_, tab| tab.as_str() == second);
    assert_eq!(
        restorable.tabs.len(),
        1,
        "reopening onto this session holds {} tabs rather than the one this daemon still has",
        restorable.tabs.len()
    );
    assert_eq!(restorable.tabs[0].id.as_str(), second);
    assert_eq!(restorable.showing.as_ref().map(TabId::as_str), Some(second.as_str()));
}

/// A window opening onto a saved arrangement shows each of its tabs once.
///
/// The failure this pins produced a window drawing the same pane in two regions, which is
/// two surfaces, two bridges, and a second one refused the terminal - a dead panel that
/// cannot be closed from inside Zeno, because closing it would close the pane the live
/// region beside it is using.
///
/// It took two things at once, which is why it needs a relaunch and the order below. A
/// window with no saved arrangement never showed it, and neither did a region opened during
/// a session: the second region came from the restore path, on top of one the daemon's first
/// bootstrap had already opened while the window was still being built.
#[test]
fn a_window_reopens_each_saved_tab_once() {
    let turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let state = daemon.zeno_config().with_file_name("window.toml");

    // The statics below outlive a test, so what the last one published is still there and
    // would answer this one's first wait instantly.
    forget_the_view();
    zeno::ffi::zeno_set_event_callback(Some(note));
    open_a_window(&daemon, &state);
    until(
        "the first window to open onto a tab",
        || tab_shown().is_some(),
        || format!("the last view the core published: {:?}", latest_view()),
    );
    let showing = tab_shown().expect("just waited for it");
    assert_eq!(machines_shown(), 1, "the first window opened more than one machine's part");

    // Everything the second launch gets, and everything a second process would get: the file
    // the first one wrote on its way out.
    turn.relaunch();
    forget_the_view();
    zeno::ffi::zeno_set_event_callback(Some(note));

    // Following, and then a wait, and only then opening. That is the app's own order - it
    // starts the core, builds a renderer, a menu and a window, and asks for the window to be
    // opened last - and the gap is where this bug lived: the daemon's first bootstrap lands
    // inside it and gives the daemon a region of its own. Dispatching both requests
    // back to back would close the gap and test nothing.
    assert_ok(&answer(request::Payload::Startup(startup(&daemon, &state))));
    until("the daemon's first bootstrap to be taken", bootstrapped, || {
        format!("the last view the core published: {:?}", latest_view())
    });
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));

    assert_eq!(
        machines_shown(),
        1,
        "the second window drew {} machines' parts for one saved arrangement, so at least one pane \
         in it is shown twice",
        machines_shown()
    );
    assert_eq!(tab_shown().as_deref(), Some(showing.as_str()));

    // And what it writes down says the same, which is what stops a window that has done this
    // once from doing it worse every launch after.
    zeno::testing::flush_arrangements();
    let written = std::fs::read_to_string(&state)
        .unwrap_or_else(|e| panic!("the second window wrote no arrangement: {e}"));
    assert_eq!(
        written.matches("[[region]]").count(),
        1,
        "the saved arrangement grew a region across a relaunch:\n{written}"
    );
}

/// An arrangement naming one tab twice still opens it once.
///
/// The other half of the same bug, and the half that decides whether anybody gets their
/// window back. A Zeno that drew a pane twice wrote two regions for it on the way out, so
/// there are files on real machines holding the same tab two and three times - and a fix that
/// only stopped new ones being written would leave those windows broken every launch, with
/// deleting the file the only way out.
///
/// The file here is one this build wrote, doubled, rather than one composed by hand: a
/// fixture that guessed at the format would keep passing after the format moved.
#[test]
fn an_arrangement_naming_one_tab_twice_opens_it_once() {
    let turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let state = daemon.zeno_config().with_file_name("window.toml");

    // The statics below outlive a test, so what the last one published is still there and
    // would answer this one's first wait instantly.
    forget_the_view();
    zeno::ffi::zeno_set_event_callback(Some(note));
    open_a_window(&daemon, &state);
    until(
        "the first window to open onto a tab",
        || tab_shown().is_some(),
        || format!("the last view the core published: {:?}", latest_view()),
    );
    let showing = tab_shown().expect("just waited for it");

    turn.relaunch();
    forget_the_view();
    zeno::ffi::zeno_set_event_callback(Some(note));

    zeno::testing::flush_arrangements();
    let written = std::fs::read_to_string(&state).expect("the first window wrote an arrangement");
    let (head, region) = written
        .split_once("[[region]]")
        .expect("the arrangement the first window wrote holds a region");
    std::fs::write(&state, format!("{head}[[region]]{region}\n[[region]]{region}"))
        .expect("the harness root is writable");

    open_a_window(&daemon, &state);
    until(
        "the second window to open onto the tab it was left on",
        || tab_shown().is_some(),
        || format!("the last view the core published: {:?}", latest_view()),
    );

    assert_eq!(
        machines_shown(),
        1,
        "the window opened {} machines' parts for a file naming one tab twice, so the pane in it is \
         drawn twice and one of the two cannot attach",
        machines_shown()
    );
    assert_eq!(tab_shown().as_deref(), Some(showing.as_str()));

    // And the file is left holding one, so the window heals rather than staying one launch
    // away from doing this again.
    zeno::testing::flush_arrangements();
    let after = std::fs::read_to_string(&state).expect("the second window wrote an arrangement");
    assert_eq!(
        after.matches("[[region]]").count(),
        1,
        "the duplicate survived into what this window wrote:\n{after}"
    );
}

/// A window somebody asked for opens onto a tab of its own.
///
/// Two windows on one machine is the arrangement this is about, and the daemon between them is
/// what makes it sharp: a pane draws in one place at a time, so a second window that opened onto
/// the tab the first one is showing takes every one of its panes away from the first. Measured
/// on 0.4.1 (kan `a_2IZ5TL6DQ`), under herdr, as four dead surfaces in the second window; on
/// zeno-daemon a bridge takes a pane over instead, and the dead surfaces are the first
/// window's.
///
/// Nothing here can see the first window's bridges, because a process holds one session. What
/// it can see is the thing that decides the outcome: which tab the second window opens onto.
/// A tab the first window was not on is a tab whose terminals are free.
///
/// The daemon holding a tab already is the whole of the setup. A launch with no saved
/// arrangement is not enough on its own - the standing rule gives every machine a region on
/// whatever tab that machine last had focused, and that is exactly the tab the window before it
/// was showing.
#[test]
fn a_window_somebody_asked_for_opens_onto_a_tab_of_its_own() {
    let turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let state = daemon.zeno_config().with_file_name("window.toml");

    // The statics below outlive a test, so what the last one published is still there and
    // would answer this one's first wait instantly.
    forget_the_view();
    zeno::ffi::zeno_set_event_callback(Some(note));
    open_a_window(&daemon, &state);
    until(
        "the first window to open onto a tab",
        || tab_shown().is_some(),
        || format!("the last view the core published: {:?}", latest_view()),
    );
    let theirs = tab_shown().expect("just waited for it");

    turn.relaunch();
    forget_the_view();
    zeno::ffi::zeno_set_event_callback(Some(note));

    // What `zeno window new` sends: no arrangement to remember, and a launch that says
    // somebody asked for it. The daemon is the same one, still holding the tab above, which is
    // what the first window would still be showing.
    assert_ok(&answer(request::Payload::Startup(Startup {
        state_path: String::new(),
        ..startup(&daemon, &state)
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));

    until(
        "the window somebody asked for to open onto something",
        || tab_shown().is_some(),
        || format!("the last view the core published: {:?}", latest_view()),
    );
    let ours = tab_shown().expect("just waited for it");
    assert_ne!(
        ours, theirs,
        "the window opened onto the tab the last one was showing ({theirs}), so on a machine \
         where that window is still open every pane in it is taken from the window showing it"
    );

    // And it remembers nothing, which is the other half: two windows writing one file means the
    // arrangement that comes back is whichever of them published last.
    zeno::testing::flush_arrangements();
    let written = std::fs::read_to_string(&state).expect("the first window wrote an arrangement");
    assert!(
        written.contains(&theirs) && !written.contains(&ours),
        "the window somebody asked for wrote over the arrangement the other one left:\n{written}"
    );
}

/// Two windows that were both open come back each on its own tabs, and only its own.
///
/// Measured on 0.7.0 (kan `a_2Mhi0EZlv`): after a full quit, both arrangements named the one tab
/// left, both windows opened onto it, and the second one's bridge took the terminal from the
/// first. Each record listed every tab its window had ever seen, because every window listed
/// every tab - so "which tabs are this window's" was an answer no file held.
///
/// Two windows cannot be open at once here, so they take turns: the first opens and makes a tab,
/// the second is a window somebody asked for and makes its own, and then each is reopened from
/// its record. A window listing the other's tab is one whose ⌘2 or click takes that tab's
/// terminals from a window still showing them.
#[test]
fn two_windows_come_back_each_on_its_own_tabs() {
    let turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let first = daemon.zeno_config().with_file_name("window-1.toml");
    let second = daemon.zeno_config().with_file_name("window-2.toml");

    forget_the_view();
    zeno::ffi::zeno_set_event_callback(Some(note));
    open_a_window(&daemon, &first);
    until(
        "the first window to open onto a tab",
        || tab_shown().is_some(),
        || format!("the last view the core published: {:?}", latest_view()),
    );
    let theirs = tab_shown().expect("just waited for it");

    turn.relaunch();
    forget_the_view();
    zeno::ffi::zeno_set_event_callback(Some(note));
    assert_ok(&answer(request::Payload::Startup(Startup { ..startup(&daemon, &second) })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
    until(
        "the second window to open onto a tab of its own",
        || tab_shown().is_some_and(|tab| tab != theirs),
        || format!("the last view the core published: {:?}", latest_view()),
    );
    let ours = tab_shown().expect("just waited for it");

    for (record, own, other) in [(&second, &ours, &theirs), (&first, &theirs, &ours)] {
        turn.relaunch();
        forget_the_view();
        zeno::ffi::zeno_set_event_callback(Some(note));
        open_a_window(&daemon, record);
        until(
            "the window to come back onto its own tab",
            || tab_shown().as_deref() == Some(own.as_str()),
            || format!("the last view the core published: {:?}", latest_view()),
        );
        until("the daemon's first bootstrap to reach the window", bootstrapped, || {
            "the daemon never said it was connected".to_string()
        });

        let listed: Vec<String> = read_window()
            .roster
            .iter()
            .flat_map(|roster| roster.tabs.iter())
            .map(|tab| tab.tab_id.clone())
            .collect();
        assert!(
            !listed.contains(other),
            "{} lists {other}, the other window's tab, beside its own {own} ({listed:?}). ⌘2 or \
             a click there takes that tab's terminals from the window showing them.",
            record.display()
        );
    }
}

/// A window Zeno comes back to still takes the tabs it was left on.
///
/// The other side of the rule above, and the reason it is a flag rather than a change of
/// behaviour: everything about a Dock launch stays as it was, including the case that matters
/// most - coming back to a session full of agents that were running before Zeno quit.
#[test]
fn a_window_zeno_comes_back_to_still_takes_what_it_was_left() {
    let turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let state = daemon.zeno_config().with_file_name("window.toml");

    forget_the_view();
    zeno::ffi::zeno_set_event_callback(Some(note));
    open_a_window(&daemon, &state);
    until(
        "the first window to open onto a tab",
        || tab_shown().is_some(),
        || format!("the last view the core published: {:?}", latest_view()),
    );
    let showing = tab_shown().expect("just waited for it");

    turn.relaunch();
    forget_the_view();
    zeno::ffi::zeno_set_event_callback(Some(note));
    open_a_window(&daemon, &state);
    until(
        "the window to come back onto the tab it was left on",
        || tab_shown().is_some(),
        || format!("the last view the core published: {:?}", latest_view()),
    );

    assert_eq!(
        tab_shown().as_deref(),
        Some(showing.as_str()),
        "a launch with an arrangement to come back to opened somewhere else"
    );
}

/// A saved region naming a pane the daemon has dropped puts the keyboard on one it holds.
///
/// Pinning what is already true rather than fixing anything, and it is worth pinning because
/// the obvious reading of the failure in `a_2IZ5TL6DQ` was that a saved pane reached a bridge.
/// It cannot: a bridge follows the tab's published tree and every pane in it is one the mirror
/// holds, so what a saved region names is only ever the keyboard's place. This says the
/// keyboard lands somewhere real, which is the part that would be a window ignoring keystrokes
/// with nothing on screen to say why.
#[test]
fn a_saved_region_naming_a_dropped_pane_puts_the_keyboard_on_one_that_is_there() {
    let turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let state = daemon.zeno_config().with_file_name("window.toml");

    forget_the_view();
    zeno::ffi::zeno_set_event_callback(Some(note));
    open_a_window(&daemon, &state);
    until(
        "the first window to open onto a tab",
        || tab_shown().is_some(),
        || format!("the last view the core published: {:?}", latest_view()),
    );

    // A second pane, so the tab survives losing one - the window's own split, so the keyboard
    // follows it and the arrangement written down names it.
    assert_ok(&answer(request::Payload::SplitPane(SplitPane {
        side: "down".to_string(),
        ..SplitPane::default()
    })));
    until(
        "the split to reach the window",
        || panes_on_screen() == 2,
        || format!("the last view the core published: {:?}", latest_view()),
    );

    turn.relaunch();
    forget_the_view();
    zeno::ffi::zeno_set_event_callback(Some(note));

    // The pane the arrangement names is gone before the window opens, which is the state a
    // relaunch meets whenever something finished while Zeno was not running.
    let held = daemon_panes(&daemon);
    let dropped = held.last().expect("the daemon holds the panes this window made");
    expect(&mut daemon.connect(), close_request(dropped), Outcome::Done);

    open_a_window(&daemon, &state);
    until(
        "the window to come back onto what is left",
        || tab_shown().is_some(),
        || format!("the last view the core published: {:?}", latest_view()),
    );

    let view = latest_view().expect("just waited for it");
    let drawn = drawn_panes(&view);
    assert!(
        drawn.contains(&view.keyboard_pane_id),
        "the keyboard is on {} and the window is drawing {drawn:?}, so every keystroke goes \
         to a pane that is not there",
        view.keyboard_pane_id
    );
}

/// A restored window says which panes it is drawing.
///
/// `on_screen` is what an agent driving Zeno reads to decide whether a pane needs surfacing,
/// and what the sidebar's shared-screen mark is built on - so a pane wrongly marked hidden
/// invites something to go and surface a pane already in front of the user. Reported on 0.4.1
/// against a restored four-pane tab, where three of the four read hidden while all four were
/// being drawn (kan `a_2Ibz6NXjV`).
///
/// Asked through `ReadWindow`, which is the surface the report came from, rather than off the
/// view events: what went wrong is a disagreement between the two halves of one answer, and
/// only the answer holds both.
#[test]
fn a_restored_window_says_which_panes_it_is_drawing() {
    let turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let state = daemon.zeno_config().with_file_name("window.toml");

    forget_the_view();
    zeno::ffi::zeno_set_event_callback(Some(note));
    open_a_window(&daemon, &state);
    until(
        "the first window to open onto a tab",
        || tab_shown().is_some(),
        || format!("the last view the core published: {:?}", latest_view()),
    );

    // Four panes in one tab, in a real split rather than a stack: the derivation only goes
    // wrong where a region shows more than one pane, so three panes would already be enough
    // and a fourth costs nothing and matches what was reported.
    for side in ["down", "right", "down"] {
        assert_ok(&answer(request::Payload::SplitPane(SplitPane {
            side: side.to_string(),
            ..SplitPane::default()
        })));
    }
    until(
        "the window to draw all four panes",
        || panes_on_screen() == 4,
        || format!("the last view the core published: {:?}", latest_view()),
    );

    turn.relaunch();
    forget_the_view();
    zeno::ffi::zeno_set_event_callback(Some(note));
    open_a_window(&daemon, &state);
    until(
        "the window to come back onto its four panes",
        || panes_on_screen() == 4,
        || format!("the last view the core published: {:?}", latest_view()),
    );

    let window = read_window();
    let drawn = window.view.as_deref().map(drawn_panes).unwrap_or_default();
    let hidden: Vec<String> = window
        .roster
        .iter()
        .flat_map(|roster| roster.tabs.iter())
        .flat_map(|tab| tab.panes.iter())
        .filter(|pane| !pane.on_screen && drawn.contains(&pane.pane_id))
        .map(|pane| pane.pane_id.clone())
        .collect();

    assert!(
        hidden.is_empty(),
        "the window is drawing {drawn:?} and reports {hidden:?} as hidden. Anything reading \
         this to decide whether a pane needs surfacing will go and surface a pane that is \
         already in front of the user."
    );
}

/// What `zeno window` would print at this moment.
fn read_window() -> zeno::proto::Window {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => window,
        other => panic!("asking what the window is showing answered {other:?}"),
    }
}

/// Starts the core against this daemon, and opens the window - what a bare `zeno` does.
fn open_a_window(daemon: &Daemon, state: &std::path::Path) {
    assert_ok(&answer(request::Payload::Startup(startup(daemon, state))));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
}

fn startup(daemon: &Daemon, state: &std::path::Path) -> Startup {
    Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        state_path: state.to_string_lossy().into_owned(),
        // Shared by every launch in a test, as it is by every window on a machine: which window
        // holds each tab is what a relaunch reads back to know which tabs are its own.
        tab_holders_path: daemon.root().join("holding/tabs.toml").to_string_lossy().into_owned(),
        ..Startup::default()
    }
}

fn machines_shown() -> usize {
    latest_view().map_or(0, |view| view.machines.len())
}

/// Every pane the window is drawing, in layout order.
fn drawn_panes(view: &ViewChanged) -> Vec<String> {
    crate::view::panes(view).into_iter().map(|pane| pane.pane_id.clone()).collect()
}

fn panes_on_screen() -> usize {
    latest_view().map(|view| drawn_panes(&view).len()).unwrap_or_default()
}

/// Every pane the daemon holds, in the order it lists them.
fn daemon_panes(daemon: &Daemon) -> Vec<String> {
    snapshot(&mut daemon.connect()).panes.into_iter().map(|pane| pane.pane).collect()
}

fn tab_shown() -> Option<String> {
    let view = latest_view()?;
    // A view with no tree is a tab the daemon has not described yet, which is not the state
    // this is waiting for.
    view.tree.as_ref()?;
    Some(view.tab_id.clone())
}

static VIEW: Mutex<Option<ViewChanged>> = Mutex::new(None);

/// Whether a daemon has reported itself connected, which is the end of a bootstrap.
///
/// The one moment in a launch a test can wait for that is not about what is on screen. The
/// subscription's first bootstrap reconciles, publishes, and only then says this - so a
/// window that has seen it has had everything the daemon's arrival was going to do to it,
/// including nothing.
static CONNECTED: AtomicBool = AtomicBool::new(false);

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which
    // is the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    match event.payload {
        Some(event::Payload::ViewChanged(view)) => {
            *VIEW.lock().expect("a panicking test poisoned the view") = Some(view);
        }
        Some(event::Payload::BackendHealth(health)) if health.state == "connected" => {
            CONNECTED.store(true, Ordering::Relaxed);
        }
        _ => {}
    }
}

fn latest_view() -> Option<ViewChanged> {
    VIEW.lock().expect("a panicking test poisoned the view").clone()
}

fn bootstrapped() -> bool {
    CONNECTED.load(Ordering::Relaxed)
}

/// Throws away what the last launch said, so a wait on the next one cannot be answered by the
/// window before it.
fn forget_the_view() {
    *VIEW.lock().expect("a panicking test poisoned the view") = None;
    CONNECTED.store(false, Ordering::Relaxed);
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    let reply = zeno::dispatch(&bytes);
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}
