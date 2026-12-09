//! Another bridge takes a pane, and this window leaves it alone.
//!
//! The property `corpus/conformance/respawn.json` calls "the plain first attach": a second
//! Muster window opening onto a pane the first is rendering must not take it away. That used
//! to hold for the dull reason that no bridge death reached the replacement policy at all.
//! Once one does, the same rule that recovers a relaunched window - attach again, with
//! `--takeover` - would answer a takeover by taking it back, and the window on the other side
//! would answer that the same way. One pane, traded at the speed a bridge starts, until both
//! windows ran out of tries.
//!
//! So the ending has to reach the policy and not only the fact. This drives it with a real
//! second bridge rather than a fabricated report, because what separates the two endings is
//! the reason the daemon gives the displaced bridge for letting it go, and the word the bridge
//! turns that into on its link.

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use muster::proto::{Problem, request};
use muster_harness::requests::{read_text, screen_text};

use crate::support::{
    Bridge, Press, Typing, answer, assert_ok, forget_typeable, problems, restarts, typeable, until,
};

/// A bridge displaced by another one says it was taken over, and the window answers that by
/// starting nothing: its `bridge_restarts` for the pane stays at zero.
#[test]
fn a_pane_taken_by_another_bridge_is_left_to_it() {
    let mut typing = Typing::start("");
    let pane = typing.pane.clone();
    assert_eq!(restarts(&pane), Some(0), "a pane nobody has replaced is on none");

    // A second bridge, asking the way a second window's replacement would. It reports to no
    // window of this one's: its own window is the other side of the trade, and dialling this
    // window's link would make it this window's bridge instead. `Typing::start` has already
    // waited for the first bridge to say it attached, so this displaces a bridge holding the
    // pane rather than racing its attach - which would be a refusal, a different ending with a
    // different answer.
    let mut thief = take_over(&typing);

    // The bridge going is what proves the takeover happened; the core logging what it decided
    // is what makes the assertion below a decision rather than a race this test won.
    until("the bridge to be displaced", || typing.bridge.has_exited(), ());
    typing.expect_logged(
        "bridge.yielded",
        "the core never decided anything about a bridge that was taken over, so the count \
         below would be read before the core had acted on the ending",
    );

    assert_eq!(
        restarts(&pane),
        Some(0),
        "this window answered a takeover by taking the pane back, which the window on the \
         other side answers the same way - the pane then belongs to whichever of them runs out \
         of replacements last"
    );

    let _ = thief.kill();
    let _ = thief.wait();
}

/// The window a pane was taken from says where it went as a warning, offers Reattach, does not
/// blame the bridge for what typing into it paints elsewhere, and gets it back with one click.
///
/// Seen with two Macs on one daemon: the displaced window raised an error with no button, then
/// ten seconds after somebody typed into the pane, a second warning saying its bridge had wedged.
/// Together they read as a dead pane, and a live session was closed over them (kan a_3B5srHrMw).
#[test]
fn a_pane_taken_over_offers_reattach_and_is_not_accused_of_not_painting() {
    let mut typing = Typing::start("");
    muster::testing::set_typeable_deadline(Duration::from_millis(300));
    muster::testing::set_painting_deadline(Duration::from_millis(300));
    let pane = typing.pane.clone();

    let mut thief = take_over(&typing);
    until("the bridge to be displaced", || typing.bridge.has_exited(), ());
    let taken = until_problem(&pane, "", "the taken-over pane to be reported");
    assert_eq!(taken.severity, "warning", "nothing is broken, so it is no error: {taken:?}");
    assert!(
        taken.detail.contains("takes it from that window"),
        "the sentence says what the button costs: {}",
        taken.detail
    );
    let remedy = taken.remedy.clone().expect("a taken-over pane offers a way back");
    assert_eq!(remedy.title, "Reattach");
    let Some(request::Payload::ReattachPane(reattach)) =
        remedy.request.as_ref().and_then(|request| request.payload.clone())
    else {
        panic!("the button sends something other than a reattach: {remedy:?}");
    };
    assert_eq!(reattach.pane_id, pane, "the button reattaches the pane it is beside");

    // Typed through the window, as somebody looking at the frozen pane would. It reaches the
    // agent, and what it paints goes to the window that has the pane.
    for key in ["KeyQ", "KeyX", "KeyJ"] {
        Press::new(key, &key.trim_start_matches("Key").to_lowercase()).send();
    }
    // Seen reaching the shell, or a window that dropped the keys would arm no watch and pass.
    until(
        "the keys typed into the taken-over pane to reach its shell",
        || read_text(&mut typing.daemon.connect(), &pane, 0, 0).text.contains("qxj"),
        || screen_text(&mut typing.daemon.connect(), &pane),
    );
    std::thread::sleep(Duration::from_millis(1_500));
    let painting = problems().into_iter().find(|problem| problem.key.ends_with(":painting"));
    assert!(
        painting.is_none(),
        "a pane whose bridge yielded was accused of having wedged: {painting:?}"
    );

    // The click, and the bridge the window then builds: its pane has had one before, so it asks
    // with `--takeover` and takes the pane back from the other window.
    forget_typeable();
    assert_ok(&answer(remedy.request.and_then(|request| request.payload).expect("checked above")));
    until(
        "the window to ask for another bridge",
        || restarts(&pane) == Some(1),
        || format!("the view still says {:?} replacements", restarts(&pane)),
    );
    let back = Bridge::spawn_taking_over(&pane, typing.daemon.socket_path(), &typing.link);
    until("the reattached bridge to attach", typeable, || {
        back.diagnosis("the pane never came back to this window")
    });
    until(
        "the taken-over problem to clear",
        || problems().iter().all(|problem| problem.key != taken.key),
        || format!("still listed: {:?}", problems()),
    );

    let _ = thief.kill();
    let _ = thief.wait();
}

/// A second bridge, asking the way a second window's replacement would. It reports to no window
/// of this one's: its own window is the other side of the trade.
fn take_over(typing: &Typing) -> Child {
    Command::new(env!("CARGO_BIN_EXE_muster-bridge"))
        .arg(&typing.pane)
        .arg("--daemon-socket")
        .arg(typing.daemon.socket_path())
        .arg("--takeover")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("cargo builds muster-bridge before this test runs")
}

/// The pane's problem with the given suffix, once the window lists it.
fn until_problem(pane: &str, suffix: &str, what: &str) -> Problem {
    let find = || {
        problems().into_iter().find(|problem| {
            problem.key.starts_with("pane:") && problem.key.ends_with(&format!("/{pane}{suffix}"))
        })
    };
    until(what, || find().is_some(), || format!("the window lists {:?}", problems()));
    find().expect("found above")
}
